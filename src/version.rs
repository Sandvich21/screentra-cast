// ── Version Manager ──────────────────────────────────────
// Provides information about the running version, and the ability to
// export/update the application itself (binary + static frontend + deps manifest).
//
// Two bundle types:
//   - state bundle (.state.tar.gz): database, uploads, backups index.
//     For migrating app state to a new device. Existing feature.
//   - update bundle (.update.tar.gz): binary + static/ + deps manifest.
//     For upgrading the running application to a new version. NEW.
//
// Update bundle import is safe: it stages the new files, validates the
// new binary, swaps them into place atomically, then restarts. If the
// new binary fails to start, it auto-rolls back to the previous one.

use crate::db::Database;
use crate::safe_archive;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use uuid::Uuid;
fn signage_data_dir() -> String {
    std::env::var("SIGNAGE_DATA_DIR").unwrap_or_else(|_| "/home/board/data".to_string())
}

fn bounded_command_status(
    mut command: Command,
    timeout: Duration,
) -> Result<std::process::ExitStatus, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to spawn command: {error}"))?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("command exceeded its timeout".to_string());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("wait command: {error}"));
            }
        }
    }
}

fn bounded_command_stdout(
    mut command: Command,
    maximum: usize,
) -> Result<(std::process::ExitStatus, Vec<u8>), String> {
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("spawn command: {error}"))?;
    let mut stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("command stdout was not piped".to_string());
        }
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut output = Vec::new();
    #[cfg(unix)]
    {
        let fd = stdout.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            let _ = child.kill();
            let _ = child.wait();
            return Err("configure command output pipe: failed to set nonblocking mode".to_string());
        }
        let mut eof = false;
        loop {
            let process_status = match child.try_wait() {
                Ok(status) => status,
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("wait command: {error}"));
                }
            };
            if let Some(status) = process_status {
                if !eof {
                    let mut chunk = [0u8; 8192];
                    loop {
                        match stdout.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(count) => {
                                output.extend_from_slice(&chunk[..count]);
                                if output.len() > maximum {
                                    return Err(format!("command output exceeded {maximum} bytes"));
                                }
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(error) => return Err(format!("read command output: {error}")),
                        }
                    }
                }
                return Ok((status, output));
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err("command exceeded 30 second timeout".to_string());
            }
            if !eof {
                let mut poll_fd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                let remaining = deadline.saturating_duration_since(Instant::now());
                let timeout_ms = remaining.as_millis().min(i32::MAX as u128) as i32;
                let poll_result = unsafe { libc::poll(&mut poll_fd, 1, timeout_ms) };
                if poll_result < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("poll command output: {error}"));
                }
                if poll_result == 0 {
                    continue;
                }
                if poll_fd.revents & (libc::POLLIN | libc::POLLHUP) != 0 {
                    let mut chunk = [0u8; 8192];
                    match stdout.read(&mut chunk) {
                        Ok(0) => eof = true,
                        Ok(count) => {
                            output.extend_from_slice(&chunk[..count]);
                            if output.len() > maximum {
                                let _ = child.kill();
                                let _ = child.wait();
                                return Err(format!("command output exceeded {maximum} bytes"));
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(error) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return Err(format!("read command output: {error}"));
                        }
                    }
                }
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    #[cfg(not(unix))]
    {
        stdout
            .take((maximum as u64).saturating_add(1))
            .read_to_end(&mut output)
            .map_err(|error| {
                let _ = child.kill();
                let _ = child.wait();
                format!("read command output: {error}")
            })?;
        if output.len() > maximum {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("command output exceeded {maximum} bytes"));
        }
        match child.wait() {
            Ok(status) => Ok((status, output)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(format!("wait command: {error}"))
            }
        }
    }
}

const MAX_UPDATE_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_LAST_UPDATE_FAILED_BYTES: usize = 64 * 1024;

fn read_bounded_file(path: &Path, maximum: usize) -> Result<Vec<u8>, String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| format!("read metadata: {error}"))?;
    if !metadata.is_file() || metadata.len() > maximum as u64 {
        return Err(format!("file exceeds {maximum} bytes or is not regular"));
    }
    let file = fs::File::open(path).map_err(|error| format!("open file: {error}"))?;
    let mut bytes = Vec::new();
    file.take((maximum + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read file: {error}"))?;
    if bytes.len() > maximum {
        return Err(format!("file exceeds {maximum} bytes"));
    }
    Ok(bytes)
}

/// Build metadata injected at compile time. Override with:
///   SIGNAGE_VERSION=v1.2.3 cargo build --release
///   SIGNAGE_BUILD_TIME=$(date -u +%Y-%m-%dT%H:%M:%SZ) cargo build --release
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PKG_NAME: &str = env!("CARGO_PKG_NAME");
pub const BUILD_TIME: &str = match option_env!("SIGNAGE_BUILD_TIME") {
    Some(t) => t,
    None => "unknown",
};
pub const GIT_COMMIT: &str = match option_env!("SIGNAGE_GIT_COMMIT") {
    Some(c) => c,
    None => "unknown",
};

/// The exact release this binary was built for (`v0.1.13-rc.3`).  It lives in `release-tag.txt` at the repository
/// root so an RC bump never touches `Cargo.toml`/`Cargo.lock`; the release workflow refuses to build when the file
/// and the published tag differ.  Update checks compare this, not the bare Cargo version.
pub fn release_tag() -> &'static str {
    include_str!("../release-tag.txt").trim()
}

/// A semantic version with full SemVer 2.0 precedence, including the pre-release part
/// (`0.1.13-rc.2 < 0.1.13-rc.3 < 0.1.13`).  Build metadata (`+...`) is ignored, as the spec requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pre: Vec<PreId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreId {
    Numeric(u64),
    Text(String),
}

impl SemVer {
    /// Parse `1.2.3`, `v1.2.3-rc.4` or `1.2.3-rc.4+build`.  Returns None for anything else.
    pub fn parse(value: &str) -> Option<SemVer> {
        let value = value.trim().trim_start_matches(['v', 'V']);
        let value = value.split('+').next()?;
        let (core, pre) = match value.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (value, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next()?.parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some(pre) => {
                let mut ids = Vec::new();
                for id in pre.split('.') {
                    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                        return None;
                    }
                    ids.push(match id.parse::<u64>() {
                        Ok(n) if id.bytes().all(|b| b.is_ascii_digit()) => PreId::Numeric(n),
                        _ => PreId::Text(id.to_string()),
                    });
                }
                ids
            }
        };
        Some(SemVer { major, minor, patch, pre })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering::*;
        match (self, other) {
            (PreId::Numeric(a), PreId::Numeric(b)) => a.cmp(b),
            (PreId::Numeric(_), PreId::Text(_)) => Less,
            (PreId::Text(_), PreId::Numeric(_)) => Greater,
            (PreId::Text(a), PreId::Text(b)) => a.cmp(b),
        }
    }
}
impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering::*;
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Equal,
                (true, false) => Greater, // a release outranks its own pre-releases
                (false, true) => Less,
                (false, false) => self.pre.cmp(&other.pre), // identifier-wise; a shorter prefix is lower
            })
    }
}
impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// The release this binary is: `release-tag.txt`, falling back to the Cargo version when the tag file is unusable.
pub fn installed_release() -> SemVer {
    SemVer::parse(release_tag())
        .or_else(|| SemVer::parse(VERSION))
        .unwrap_or(SemVer { major: 0, minor: 0, patch: 0, pre: Vec::new() })
}

/// Is `candidate` (a tag such as `v0.1.13-rc.3`) strictly newer than what is installed?  Unparseable tags are never
/// offered: without a comparison they could just as well be a downgrade.
pub fn is_newer_than_installed(candidate: &str) -> bool {
    SemVer::parse(candidate).map_or(false, |candidate| candidate > installed_release())
}

/// Is `candidate` newer than `installed`?  Both are tags or versions.  Used by the client update channel.
pub fn is_newer_release_than(candidate: &str, installed: &str) -> Option<bool> {
    Some(SemVer::parse(candidate)? > SemVer::parse(installed)?)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionInfo {
    pub version: String,
    /// Exact installed release tag (`v0.1.13-rc.3`); `version` is only the Cargo base version.
    #[serde(default)]
    pub release_tag: String,
    pub pkg_name: String,
    pub build_time: String,
    pub git_commit: String,
    /// Machine uptime from `/proc/uptime`.  Distinct from `process_uptime_seconds`.
    pub uptime_seconds: u64,
    /// Seconds this server process has been running.  Use this to detect a restart; machine uptime does not reset.
    #[serde(default)]
    pub process_uptime_seconds: u64,
    pub binary_path: String,
    pub install_dir: String,
    pub database_path: String,
    pub static_dir: String,
    pub backups_dir: String,
    pub uploads_dir: String,
}

/// Collect version + system info. Called by `GET /api/version`.
pub fn collect_version_info() -> VersionInfo {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("unknown"));
    let install_dir = exe
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string());

    let local_share = signage_data_dir();

    VersionInfo {
        version: VERSION.to_string(),
        release_tag: release_tag().to_string(),
        pkg_name: PKG_NAME.to_string(),
        build_time: BUILD_TIME.to_string(),
        git_commit: GIT_COMMIT.to_string(),
        uptime_seconds: uptime_seconds(),
        process_uptime_seconds: process_uptime_seconds(),
        binary_path: exe.to_string_lossy().to_string(),
        install_dir,
        database_path: format!("{}/signage.db", local_share),
        static_dir: static_dir_path().to_string_lossy().to_string(),
        backups_dir: format!("{}/backups", install_dir_for_static()),
        uploads_dir: format!("{}/uploads", local_share),
    }
}

pub fn configured_service() -> (String, &'static str) {
    if let Ok(name) = std::env::var("SIGNAGE_SERVICE_NAME") {
        let name = name.trim();
        let kind = match std::env::var("SIGNAGE_SERVICE_KIND").ok().as_deref() {
            Some("user") => "user",
            Some("system") | None => "system",
            _ => "",
        };
        let allowed = [
            ("screentra-cast-server.service", "system"),
            ("signage.service", "system"),
            ("screentra-cast-server.service", "user"),
            ("signage-server.service", "user"),
        ];
        if allowed.iter().any(|(candidate, candidate_kind)| {
            *candidate == name && *candidate_kind == kind
        }) {
            return (name.to_string(), kind);
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        for name in ["screentra-cast-server.service", "signage-server.service"] {
            if Path::new(&format!("{home}/.config/systemd/user/{name}")).exists() {
                return (name.to_string(), "user");
            }
        }
    }
    for name in ["screentra-cast-server.service", "signage.service"] {
        if ["/etc/systemd/system", "/lib/systemd/system"]
            .iter()
            .any(|dir| Path::new(&format!("{dir}/{name}")).exists())
        {
            return (name.to_string(), "system");
        }
    }
    ("screentra-cast-server.service".to_string(), "system")
}

/// Exit status the server uses to ask systemd for a restart after an in-app update (EX_TEMPFAIL).  The shipped
/// unit lists it in `RestartForceExitStatus=`/`SuccessExitStatus=`; units written by older installers
/// (`Restart=on-failure`) restart on any non-zero exit, so they honor it too.
pub const RESTART_EXIT_CODE: i32 = 75;
/// Delay before the process exits, so the HTTP response that reports the successful update is flushed first.
const RESTART_EXIT_DELAY: Duration = Duration::from_millis(2500);

/// How the server gets restarted after an update or rollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartPlan {
    /// A user service: `systemctl --user restart` needs no privileges.
    UserSystemctl,
    /// A system service whose hardened unit (NoNewPrivileges=yes) cannot run `sudo systemctl restart`: exit with
    /// `RESTART_EXIT_CODE` after the response and let systemd's `Restart=` bring the new binary up.
    SupervisorExit,
    /// Not supervised (dev run, or a unit with no restart policy): the legacy `sudo -n systemctl restart`.
    SudoSystemctl,
}

/// What `systemctl show` told us about the running service.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceSupervision {
    pub main_pid: Option<u32>,
    pub restart: String,
    pub restart_force_exit_status: String,
}

impl ServiceSupervision {
    /// Parse `systemctl show -p MainPID -p Restart -p RestartForceExitStatus` (`Key=value` lines).
    pub fn parse(output: &str) -> ServiceSupervision {
        let mut parsed = ServiceSupervision::default();
        for line in output.lines() {
            match line.split_once('=') {
                Some(("MainPID", value)) => parsed.main_pid = value.trim().parse().ok(),
                Some(("Restart", value)) => parsed.restart = value.trim().to_string(),
                Some(("RestartForceExitStatus", value)) => parsed.restart_force_exit_status = value.trim().to_string(),
                _ => {}
            }
        }
        parsed
    }

    /// systemd restarts this process after exit status 75: `Restart=` covers any non-zero exit, or 75 is forced.
    pub fn restarts_on_exit_code(&self) -> bool {
        matches!(self.restart.as_str(), "on-failure" | "always")
            || self.restart_force_exit_status.split_whitespace().any(|status| status == "75" || status == "EX_TEMPFAIL")
    }
}

/// Pick the restart method.  `supervision` is None when systemd could not be asked.  The exit is only used when
/// systemd confirms that *this* process is the unit's main process and that it will restart it; otherwise exiting
/// would simply take a dev or manually started server down.
pub fn choose_restart_plan(kind: &str, supervision: Option<&ServiceSupervision>, own_pid: u32) -> RestartPlan {
    if kind == "user" {
        return RestartPlan::UserSystemctl;
    }
    match supervision {
        Some(info) if info.main_pid == Some(own_pid) && info.restarts_on_exit_code() => RestartPlan::SupervisorExit,
        _ => RestartPlan::SudoSystemctl,
    }
}

fn query_supervision(service: &str) -> Option<ServiceSupervision> {
    let mut command = Command::new("systemctl");
    command
        .args(["show", "-p", "MainPID", "-p", "Restart", "-p", "RestartForceExitStatus", service]);
    let (status, stdout) = bounded_command_stdout(command, 16 * 1024).ok()?;
    status.success().then(|| ServiceSupervision::parse(&String::from_utf8_lossy(&stdout)))
}

pub fn restart_configured_service() -> Result<(), String> {
    // Unit tests must never restart a real service (see backup_api::systemctl_action).
    #[cfg(test)]
    {
        return Err("restart skipped in unit tests".to_string());
    }
    #[cfg(not(test))]
    {
        let (service, kind) = configured_service();
        restart_service(&service, kind)
    }
}

/// Restart `service`.  Returns once the restart is under way: for `SupervisorExit` that means "scheduled", the
/// process leaves a moment later so the caller can still answer its HTTP request.
#[cfg(not(test))]
pub fn restart_service(service: &str, kind: &str) -> Result<(), String> {
    let supervision = if kind == "user" { None } else { query_supervision(service) };
    match choose_restart_plan(kind, supervision.as_ref(), std::process::id()) {
        RestartPlan::SupervisorExit => {
            log::warn!(
                "restarting {service} by exiting with status {RESTART_EXIT_CODE}; systemd (Restart=) starts the new binary"
            );
            std::thread::spawn(|| {
                std::thread::sleep(RESTART_EXIT_DELAY);
                std::process::exit(RESTART_EXIT_CODE);
            });
            Ok(())
        }
        plan => {
            let mut command = if plan == RestartPlan::UserSystemctl {
                let mut command = Command::new("systemctl");
                command.arg("--user");
                command
            } else {
                let mut command = Command::new("sudo");
                command.arg("-n").arg("systemctl");
                command
            };
            command.arg("restart").arg(service);
            let status = bounded_command_status(command, Duration::from_secs(30))
                .map_err(|error| format!("restart {service}: {error}"))?;
            if status.success() {
                Ok(())
            } else {
                Err(format!("restart {service} exited with {:?}", status.code()))
            }
        }
    }
}

/// Find the install/base directory that owns `static/`.
///
/// Supports both installed deployments (`/opt/digital-signage/static`) and
/// source-tree/dev deployments where the running binary is under
/// `target/{debug,release}/signage` but static files live at `../.. /static`.
pub fn install_dir_for_static() -> String {
    static_dir_path()
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string())
}

/// Find the static directory currently used by this instance.
pub fn static_dir_path() -> PathBuf {
    // Installed layout first.
    let installed = PathBuf::from("/opt/digital-signage/static");
    if installed.exists() {
        return installed;
    }

    // Optional explicit override for unusual deployments.
    if let Ok(p) = std::env::var("SIGNAGE_STATIC_DIR") {
        let path = PathBuf::from(p);
        if path.exists() {
            return path;
        }
    }

    // Source-tree layout. If current_exe is target/debug/signage or
    // target/release/signage, repo root is two parents above target profile.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(profile_dir) = exe.parent() {
            let sibling = profile_dir.join("static");
            if sibling.exists() {
                return sibling;
            }
            if let Some(target_dir) = profile_dir.parent() {
                if let Some(repo_dir) = target_dir.parent() {
                    let repo_static = repo_dir.join("static");
                    if repo_static.exists() {
                        return repo_static;
                    }
                }
            }
            return sibling;
        }
    }

    PathBuf::from("static")
}

pub fn uptime_seconds() -> u64 {
    // Read /proc/uptime — Linux-specific, but the kiosk is Linux.  This is the machine's uptime, not the process's.
    if let Ok(bytes) = read_bounded_file(Path::new("/proc/uptime"), 4096) {
        if let Ok(s) = std::str::from_utf8(&bytes) {
            if let Some(first) = s.split_whitespace().next() {
                if let Ok(f) = first.parse::<f64>() {
                    return f as u64;
                }
            }
        }
    }
    0
}

static PROCESS_STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Record the process start time.  Called from `main` so `/api/version` measures from boot, not the first request.
pub fn mark_process_start() {
    let _ = PROCESS_STARTED.get_or_init(Instant::now);
}

/// Seconds this process has been running.  Independent of the machine uptime in `uptime_seconds`.
pub fn process_uptime_seconds() -> u64 {
    mark_process_start();
    PROCESS_STARTED
        .get()
        .map(|start| start.elapsed().as_secs())
        .unwrap_or(0)
}

// ── State export/import (for migration to a new device) ──

/// Copy backup metadata entries while excluding large archive payloads.
fn copy_backup_index_entries(src: &Path, dst: &Path) -> Result<(), String> {
    copy_backup_index_entries_bounded(src, dst, 10_000)
}

fn copy_backup_index_entries_bounded(
    src: &Path,
    dst: &Path,
    maximum_entries: usize,
) -> Result<(), String> {
    let entries = fs::read_dir(src).map_err(|e| format!("read backups: {e}"))?;
    for (scanned_entries, entry) in entries.enumerate() {
        if scanned_entries >= maximum_entries {
            return Err("backup directory contains too many entries".to_string());
        }
        let entry = entry.map_err(|e| format!("read backup entry: {e}"))?;
        let from = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.ends_with(".tar.gz") {
            continue;
        }
        let to = dst.join(&name);
        let metadata = fs::symlink_metadata(&from)
            .map_err(|e| format!("stat backup entry {}: {e}", from.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("backup entry is a symlink: {}", from.display()));
        }
        if metadata.is_dir() {
            copy_dir_recursive(&from, &to)
                .map_err(|e| format!("copy backup directory {}: {e}", from.display()))?;
        } else if metadata.is_file() {
            fs::copy(&from, &to)
                .map_err(|e| format!("copy backup file {}: {e}", from.display()))?;
        } else {
            return Err(format!("unsupported backup entry: {}", from.display()));
        }
    }
    Ok(())
}

/// Bundle the entire app state into a tarball at the given destination path.
/// Includes: database, uploaded files, backups, static/.
pub fn export_state_bundle(dest: &Path) -> Result<(), String> {
    let local_share = signage_data_dir();
    let install_dir = install_dir_for_static();

    // Create a temp staging directory (in the install dir to avoid /tmp being a tmpfs).
    let stage = std::path::PathBuf::from(install_dir_for_static())
        .join(format!(".signage-export-{}", Uuid::new_v4()));
    fs::create_dir_all(&stage).map_err(|e| format!("create staging dir: {}", e))?;

    // 1. Copy the database
    let db_src = format!("{}/signage.db", local_share);
    if Path::new(&db_src).exists() {
        fs::copy(&db_src, stage.join("signage.db")).map_err(|e| format!("copy db: {}", e))?;
    }

    // 2. Copy uploads (user-uploaded files: music, images, etc.)
    let uploads_src = format!("{}/uploads", local_share);
    if Path::new(&uploads_src).exists() {
        copy_dir_recursive(Path::new(&uploads_src), &stage.join("uploads"))
            .map_err(|e| format!("copy uploads: {}", e))?;
    }

    // 3. Copy backups INDEX only (skip the .tar.gz files which can be huge)
    let backups_src = format!("{}/backups", install_dir);
    let backups_dst = stage.join("backups");
    fs::create_dir_all(&backups_dst).ok();
    if Path::new(&backups_src).exists() {
        copy_backup_index_entries(Path::new(&backups_src), &backups_dst)?;
    }

    // 4. Add a manifest with version info
    let info = collect_version_info();
    let manifest = serde_json::to_string_pretty(&info).unwrap_or_default();
    fs::write(stage.join("manifest.json"), manifest)
        .map_err(|e| format!("write manifest: {}", e))?;

    // 5. Tar it all up
    let mut tar_command = Command::new("tar");
    let stage_parent = stage
        .parent()
        .ok_or_else(|| "staging directory has no parent".to_string())?;
    tar_command
        .arg("-czf")
        .arg(dest)
        .arg("-C")
        .arg(stage_parent)
        .arg(stage.file_name().unwrap());
    let tar_status = bounded_command_status(tar_command, Duration::from_secs(10 * 60));
    match tar_status {
        Ok(s) if s.success() => {
            // Best-effort cleanup
            let _ = fs::remove_dir_all(&stage);
            Ok(())
        }
        Ok(s) => Err(format!("tar exited with {:?}", s.code())),
        Err(e) => Err(format!("failed to run tar: {}", e)),
    }
}

/// Restore the state from a tarball produced by `export_state_bundle`.
/// WARNING: this OVERWRITES the current database, uploads, and backups.
pub fn import_state_bundle(src: &Path) -> Result<(), String> {
    if !src.exists() {
        return Err(format!("Source tarball not found: {}", src.display()));
    }

    let local_share = signage_data_dir();
    let install_dir = install_dir_for_static();

    // Create a temp extraction directory
    let stage = std::path::PathBuf::from(install_dir_for_static())
        .join(format!(".signage-import-{}", Uuid::new_v4()));
    fs::create_dir_all(&stage).map_err(|e| format!("create staging dir: {}", e))?;

    if let Err(error) = safe_archive::extract_tar_gz(src, &stage, 0) {
        let _ = fs::remove_dir_all(&stage);
        return Err(format!("safe archive extraction failed: {error}"));
    }

    // 2. Find the actual extracted subdirectory (tar -C creates a subdir matching the original name)
    let mut extracted = None;
    if let Ok(entries) = fs::read_dir(&stage) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                extracted = Some(entry.path());
                break;
            }
        }
    }
    let extracted = extracted.ok_or_else(|| "no extracted directory found".to_string())?;

    // 3. Restore the database
    let db_src = extracted.join("signage.db");
    if db_src.exists() {
        fs::create_dir_all(&local_share).ok();
        // Back up the current DB first (in case something goes wrong)
        let db_dest = format!("{}/signage.db", local_share);
        if Path::new(&db_dest).exists() {
            let backup_path = format!("{}/signage.db.before-import", local_share);
            let _ = fs::copy(&db_dest, &backup_path);
        }
        fs::copy(&db_src, &db_dest).map_err(|e| format!("restore db: {e}"))?;
        // Sanitize the freshly-restored DB: drop any leftover legacy Phase 3
        // tables that may be in the bundle. The migration's idempotent DROPs
        // would handle this on next startup, but sanitizing here means the
        // next restart doesn't have to touch the dead data, and the export
        // immediately after an import never re-bundles the legacy tables.
        // Best-effort: log on failure but don't abort the import.
        if let Err(e) = Database::sanitize_imported_db(Path::new(&db_dest)) {
            log::warn!(
                "import sanitizer could not clean {}: {} (will be cleaned at next startup)",
                db_dest,
                e
            );
        }
    }

    // 4. Restore uploads
    let uploads_src = extracted.join("uploads");
    if uploads_src.exists() {
        let dest = format!("{}/uploads", local_share);
        let _ = fs::create_dir_all(&dest);
        // Remove existing uploads and replace
        let _ = fs::remove_dir_all(&dest);
        copy_dir_recursive(&uploads_src, Path::new(&dest))
            .map_err(|e| format!("restore uploads: {}", e))?;
    }

    // 5. Restore backups
    let backups_src = extracted.join("backups");
    if backups_src.exists() {
        let dest = format!("{}/backups", install_dir);
        let _ = fs::create_dir_all(&dest);
        let _ = fs::remove_dir_all(&dest);
        copy_dir_recursive(&backups_src, Path::new(&dest))
            .map_err(|e| format!("restore backups: {}", e))?;
    }

    // 6. Cleanup
    let _ = fs::remove_dir_all(&stage);
    Ok(())
}

// ── Update Bundle export/import (for upgrading the application) ──

/// Manifest embedded in every update bundle. Records the version of the
/// binary and the SHA256 of the `signage` binary inside the bundle so the
/// importer can verify the download wasn't corrupted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateManifest {
    /// Migration metadata (matches VersionInfo for the source server)
    pub version: String,
    pub pkg_name: String,
    pub build_time: String,
    pub git_commit: String,
    /// 0.1.13-rc.3: the exact release tag this bundle was built for (e.g. `v0.1.13-rc.3`); covered by the manifest
    /// signature.  Absent in older bundles, which only carry the bare Cargo `version`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub release_tag: String,
    pub source_binary_path: String,
    pub source_install_dir: String,

    /// Binary SHA256 (hex) — verify after upload
    pub binary_sha256: String,
    pub binary_size_bytes: u64,
    /// Canonical SHA256 of every application-static file in the bundle.
    pub static_sha256: String,

    /// Files included in the bundle
    pub has_binary: bool,
    pub has_static: bool,
    pub has_changelog: bool,

    /// 0.1.12: the bundle carries the signed first-party add-on packages in `addon-seed/` (seeded on start).
    /// Both fields are covered by the manifest signature; absent in older bundles.
    #[serde(default)]
    pub has_addon_seed: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub addon_seed_sha256: String,

    /// 0.1.13: add-on helper executables (`screentra-addon-host`, `screentra-addon-launch`) carried in
    /// `helpers/`, name -> SHA256.  Covered by the manifest signature; installed next to the server binary.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub helpers: std::collections::BTreeMap<String, String>,

    /// Detected runtime dependencies. The importer checks these are present
    /// before swapping the binary.
    pub runtime_dependencies: RuntimeDeps,

    /// When the bundle was created
    pub exported_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeDeps {
    /// Names of executables that must be on PATH
    pub binaries: Vec<String>,
    /// Names of shared libraries that the binary depends on (best-effort)
    pub shared_libs: Vec<String>,
}

impl Default for RuntimeDeps {
    fn default() -> Self {
        RuntimeDeps {
            binaries: vec![
                "systemctl".to_string(),
                "tar".to_string(),
                "openssl".to_string(),
            ],
            shared_libs: vec![],
        }
    }
}

/// Detect the runtime dependencies the running binary has. Best-effort:
/// scans the binary for NEEDED entries via `ldd`, and probes PATH for
/// the well-known tooling.
pub fn detect_runtime_deps() -> RuntimeDeps {
    let binaries = vec![
        "systemctl".to_string(),
        "tar".to_string(),
        "openssl".to_string(),
    ];

    let mut shared_libs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        let mut command = Command::new("ldd");
        command.arg(&exe);
        if let Ok((_, stdout)) = bounded_command_stdout(command, 64 * 1024) {
            if let Ok(s) = String::from_utf8(stdout) {
                for line in s.lines() {
                    // "libssl.so.3 => /usr/lib/..."
                    if let Some(name) = line.split_whitespace().next() {
                        // Strip the .so.N suffix to dedupe
                        let base = name.split(".so").next().unwrap_or(name);
                        if !shared_libs.contains(&base.to_string()) {
                            shared_libs.push(base.to_string());
                        }
                    }
                }
            }
        }
    }

    RuntimeDeps {
        binaries,
        shared_libs,
    }
}

/// SHA256 of a file as hex.
pub fn sha256_of_file(path: &Path) -> Result<String, String> {
    let mut f = fs::File::open(path).map_err(|e| format!("open {}: {}", path.display(), e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("read {}: {}", path.display(), e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Canonical SHA256 of a directory tree. File paths are sorted and included
/// alongside their contents so a signed manifest protects both filenames and
/// frontend bytes, not only the server binary.
pub fn sha256_of_directory(path: &Path) -> Result<String, String> {
    const MAX_DIRECTORY_FILES: usize = 100_000;
    const MAX_DIRECTORY_ENTRIES: usize = 200_000;
    const MAX_DIRECTORY_BYTES: u64 = 512 * 1024 * 1024;
    let mut files = Vec::new();
    let mut total_bytes = 0u64;
    let mut scanned_entries = 0usize;
    collect_directory_files(
        path,
        path,
        &mut files,
        &mut total_bytes,
        &mut scanned_entries,
        MAX_DIRECTORY_ENTRIES,
        MAX_DIRECTORY_FILES,
        MAX_DIRECTORY_BYTES,
    )?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    for (relative, absolute) in files {
        hasher.update(relative.as_bytes());
        hasher.update([0]);
        let mut file = fs::File::open(&absolute)
            .map_err(|e| format!("open {}: {}", absolute.display(), e))?;
        let mut buf = [0u8; 8192];
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| format!("read {}: {}", absolute.display(), e))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        hasher.update([0]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn collect_directory_files(
    root: &Path,
    current: &Path,
    files: &mut Vec<(String, PathBuf)>,
    total_bytes: &mut u64,
    scanned_entries: &mut usize,
    maximum_entries: usize,
    maximum_files: usize,
    maximum_bytes: u64,
) -> Result<(), String> {
    for entry in
        fs::read_dir(current).map_err(|e| format!("read directory {}: {}", current.display(), e))?
    {
        *scanned_entries = scanned_entries.saturating_add(1);
        if *scanned_entries > maximum_entries {
            return Err("directory contains too many entries".to_string());
        }
        let entry = entry.map_err(|e| format!("read directory entry: {e}"))?;
        let absolute = entry.path();
        let metadata = fs::symlink_metadata(&absolute)
            .map_err(|e| format!("stat directory entry {}: {}", absolute.display(), e))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("directory contains symlink: {}", absolute.display()));
        }
        if metadata.is_dir() {
            collect_directory_files(
                root,
                &absolute,
                files,
                total_bytes,
                scanned_entries,
                maximum_entries,
                maximum_files,
                maximum_bytes,
            )?;
        } else if metadata.is_file() {
            if files.len() >= maximum_files {
                return Err("directory contains too many files".to_string());
            }
            *total_bytes = total_bytes
                .checked_add(metadata.len())
                .ok_or_else(|| "directory size exceeds its bound".to_string())?;
            if *total_bytes > maximum_bytes {
                return Err("directory contents exceed their size bound".to_string());
            }
            let relative = absolute
                .strip_prefix(root)
                .map_err(|e| format!("relative static path: {e}"))?
                .to_string_lossy()
                .replace('\\', "/");
            files.push((relative, absolute));
        }
    }
    Ok(())
}

/// Size of a file in bytes.
pub fn file_size(path: &Path) -> Result<u64, String> {
    let m = fs::metadata(path).map_err(|e| format!("stat {}: {}", path.display(), e))?;
    Ok(m.len())
}

fn update_signing_key_path() -> PathBuf {
    std::env::var_os("SCREENTRA_CAST_UPDATE_SIGNING_KEY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/screentra-cast/server-update-signing.key"))
}

fn update_verify_key_path() -> PathBuf {
    std::env::var_os("SCREENTRA_CAST_UPDATE_VERIFY_KEY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/screentra-cast/server-update-signing.pub"))
}

fn sign_update_manifest(manifest: &Path, signature: &Path) -> Result<(), String> {
    let key = update_signing_key_path();
    if !key.is_file() {
        return Err(format!(
            "update signing key is missing: {}",
            key.display()
        ));
    }
    let mut command = Command::new("openssl");
    command
        .args(["pkeyutl", "-sign", "-rawin", "-inkey"])
        .arg(&key)
        .args(["-in"])
        .arg(manifest)
        .args(["-out"])
        .arg(signature);
    let status = bounded_command_status(command, Duration::from_secs(30))
        .map_err(|e| format!("run update signing verifier: {e}"))?;
    if !status.success() {
        return Err("openssl could not sign update manifest".to_string());
    }
    Ok(())
}

fn verify_update_manifest_signature(
    manifest: &Path,
    signature: &Path,
    public_key: &Path,
) -> Result<(), String> {
    if !signature.is_file() {
        return Err("bundle is missing manifest.sig".to_string());
    }
    if !public_key.is_file() {
        return Err(format!(
            "approved update public key is missing: {}",
            public_key.display()
        ));
    }
    let mut command = Command::new("openssl");
    command
        .args(["pkeyutl", "-verify", "-rawin", "-pubin", "-inkey"])
        .arg(public_key)
        .args(["-sigfile"])
        .arg(signature)
        .args(["-in"])
        .arg(manifest);
    let status = bounded_command_status(command, Duration::from_secs(30))
        .map_err(|e| format!("run update signature verification: {e}"))?;
    if !status.success() {
        return Err("manifest signature verification failed".to_string());
    }
    Ok(())
}

/// Bundle directory (and install-dir directory) holding the signed first-party add-on packages.
pub const ADDON_SEED_DIR: &str = "addon-seed";
/// Release builds point this at the directory of signed `.scpkg` files to put into the bundle.
pub const ENV_ADDON_SEED_EXPORT_DIR: &str = "SCREENTRA_CAST_ADDON_SEED_EXPORT_DIR";
const MAX_ADDON_SEED_FILES: usize = 64;
/// Bundle directory holding the add-on helper executables.
pub const HELPERS_DIR: &str = "helpers";
/// Release builds point this at the directory holding the built helper executables.
pub const ENV_ADDON_HELPERS_EXPORT_DIR: &str = "SCREENTRA_CAST_ADDON_HELPERS_EXPORT_DIR";
/// The only helper names a bundle may carry (the server looks for them next to its own binary).
pub const BUNDLE_HELPER_NAMES: [&str; 2] = [
    crate::addon_runtime::provider::HELPER_NAME,
    crate::addon_runtime::service::LAUNCH_NAME,
];

/// Copy the known helper executables of `src` into `dst` and return name -> SHA256.  The provider helper is
/// required (a release that asked for helpers must not ship without it); the launcher is optional.
fn stage_addon_helpers(src: &Path, dst: &Path) -> Result<std::collections::BTreeMap<String, String>, String> {
    fs::create_dir_all(dst).map_err(|e| format!("create helper staging dir: {e}"))?;
    let mut out = std::collections::BTreeMap::new();
    for name in BUNDLE_HELPER_NAMES {
        let path = src.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() => {
                fs::copy(&path, dst.join(name)).map_err(|e| format!("copy helper {name}: {e}"))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(dst.join(name), fs::Permissions::from_mode(0o755));
                }
                out.insert(name.to_string(), sha256_of_file(&dst.join(name))?);
            }
            Ok(_) => return Err(format!("helper {} is not a regular file", path.display())),
            Err(_) if name == crate::addon_runtime::service::LAUNCH_NAME => {}
            Err(e) => return Err(format!("helper {} missing: {e}", path.display())),
        }
    }
    Ok(out)
}

/// Verify the bundle's helpers against the signed manifest (only known names, exact SHA256).
fn verify_bundle_helpers(extracted: &Path, manifest: &UpdateManifest) -> Result<(), String> {
    for (name, want) in &manifest.helpers {
        if !BUNDLE_HELPER_NAMES.contains(&name.as_str()) {
            return Err(format!("bundle lists unknown helper `{name}`"));
        }
        let path = extracted.join(HELPERS_DIR).join(name);
        let meta = fs::symlink_metadata(&path).map_err(|e| format!("bundle helper {name}: {e}"))?;
        if !meta.file_type().is_file() {
            return Err(format!("bundle helper {name} is not a regular file"));
        }
        let got = sha256_of_file(&path)?;
        if &got != want {
            return Err(format!("helper {name} SHA256 mismatch: expected {want}, got {got}"));
        }
    }
    Ok(())
}

/// Install the verified helpers next to the server binary (copy to a temp name, chmod 0755, rename).
fn install_bundle_helpers(extracted: &Path, manifest: &UpdateManifest, bin_dir: &Path) -> Result<(), String> {
    for name in manifest.helpers.keys() {
        let src = extracted.join(HELPERS_DIR).join(name);
        let dst = bin_dir.join(name);
        let tmp = bin_dir.join(format!(".{name}.new.{}", Uuid::new_v4()));
        fs::copy(&src, &tmp).map_err(|e| format!("stage helper {name}: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
        }
        if let Err(e) = fs::rename(&tmp, &dst) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("install helper {name}: {e}"));
        }
    }
    Ok(())
}
const MAX_ADDON_SEED_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Copy the `*.scpkg` files (regular files only, nothing else) of `src` into `dst`.  An empty or missing source
/// is an error: a release that asked for seed packages must not silently ship without them.
fn stage_addon_seed(src: &Path, dst: &Path) -> Result<(), String> {
    let entries = fs::read_dir(src).map_err(|e| format!("read add-on seed dir {}: {e}", src.display()))?;
    fs::create_dir_all(dst).map_err(|e| format!("create add-on seed staging dir: {e}"))?;
    let mut count = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| format!("inspect {}: {e}", path.display()))?;
        let is_pkg = path.extension().and_then(|e| e.to_str()) == Some("scpkg");
        if !is_pkg {
            continue;
        }
        if !meta.file_type().is_file() || meta.len() > MAX_ADDON_SEED_FILE_BYTES {
            return Err(format!("add-on seed {} is not a regular file of acceptable size", path.display()));
        }
        count += 1;
        if count > MAX_ADDON_SEED_FILES {
            return Err("too many add-on seed packages".to_string());
        }
        let name = path.file_name().ok_or_else(|| "add-on seed file has no name".to_string())?;
        fs::copy(&path, dst.join(name)).map_err(|e| format!("copy add-on seed {}: {e}", path.display()))?;
    }
    if count == 0 {
        return Err(format!("no .scpkg add-on seed packages in {}", src.display()));
    }
    Ok(())
}

/// Replace `<install dir>/addon-seed` with the bundle's copy (staged next to it, then renamed).  The packages are
/// verified again by the add-on trust store when the server seeds them.
fn install_addon_seed(new_seed: &Path, install_dir: &Path, ts: i64) -> Result<(), String> {
    let target = install_dir.join(ADDON_SEED_DIR);
    let next = install_dir.join(format!("{ADDON_SEED_DIR}.next.{ts}"));
    let old = install_dir.join(format!("{ADDON_SEED_DIR}.old.{ts}"));
    let _ = fs::remove_dir_all(&next);
    copy_dir_recursive_excluding(new_seed, &next, &[]).map_err(|e| format!("stage add-on seed: {e}"))?;
    if target.exists() {
        fs::rename(&target, &old).map_err(|e| format!("move old add-on seed aside: {e}"))?;
    }
    if let Err(e) = fs::rename(&next, &target) {
        let _ = fs::rename(&old, &target);
        return Err(format!("install add-on seed: {e}"));
    }
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

/// Build an update bundle at the given destination. The bundle contains:
///   - signage          (the running binary)
///   - static/          (the frontend dir, excluding server-local CA trust)
///   - CHANGELOG.md     (optional, if present)
///   - manifest.json    (version info + binary SHA256 + runtime deps)
///   - manifest.sig     (detached Ed25519 signature over manifest.json)
pub fn export_update_bundle(dest: &Path) -> Result<UpdateManifest, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {}", e))?;
    let install_dir = install_dir_for_static();
    let static_dir = static_dir_path();

    if !exe.exists() {
        return Err(format!("binary not found at {}", exe.display()));
    }
    if !static_dir.exists() {
        return Err(format!("static dir not found at {}", static_dir.display()));
    }

    // Stage to a temp dir
    let stage = PathBuf::from(&install_dir)
        .join(format!(".signage-update-export-{}", Uuid::new_v4()));
    fs::create_dir_all(&stage).map_err(|e| format!("create staging dir: {}", e))?;

    // 1. Copy the binary
    let binary_name = "signage";
    fs::copy(&exe, stage.join(binary_name)).map_err(|e| format!("copy binary: {}", e))?;

    // 2. Copy static/
    let static_dst = stage.join("static");
    copy_dir_recursive_excluding(
        &static_dir,
        &static_dst,
        &["uploads", "backups", "screentra-cast-signage-ca.crt"],
    )
    .map_err(|e| format!("copy static: {}", e))?;

    // 3. Copy CHANGELOG.md if present (source repo only; not always there)
    let changelog_src = PathBuf::from(&install_dir).join("CHANGELOG.md");
    let has_changelog = changelog_src.exists();
    if has_changelog {
        let _ = fs::copy(&changelog_src, stage.join("CHANGELOG.md"));
    }

    // 3b. First-party add-on seed packages (release builds: SCREENTRA_CAST_ADDON_SEED_EXPORT_DIR).
    let seed_dst = stage.join(ADDON_SEED_DIR);
    let has_addon_seed = match std::env::var_os(ENV_ADDON_SEED_EXPORT_DIR) {
        Some(dir) => {
            if let Err(e) = stage_addon_seed(Path::new(&dir), &seed_dst) {
                let _ = fs::remove_dir_all(&stage);
                return Err(e);
            }
            true
        }
        None => false,
    };
    let addon_seed_sha256 = if has_addon_seed { sha256_of_directory(&seed_dst)? } else { String::new() };

    // 3c. Add-on helper executables (release builds: SCREENTRA_CAST_ADDON_HELPERS_EXPORT_DIR).
    let helpers = match std::env::var_os(ENV_ADDON_HELPERS_EXPORT_DIR) {
        Some(dir) => match stage_addon_helpers(Path::new(&dir), &stage.join(HELPERS_DIR)) {
            Ok(h) => h,
            Err(e) => {
                let _ = fs::remove_dir_all(&stage);
                return Err(e);
            }
        },
        None => std::collections::BTreeMap::new(),
    };

    // 4. Build the manifest
    let binary_sha256 = sha256_of_file(&exe)?;
    let binary_size = file_size(&exe)?;
    let runtime_dependencies = detect_runtime_deps();

    let manifest = UpdateManifest {
        version: VERSION.to_string(),
        pkg_name: PKG_NAME.to_string(),
        build_time: BUILD_TIME.to_string(),
        git_commit: GIT_COMMIT.to_string(),
        release_tag: release_tag().to_string(),
        source_binary_path: exe.to_string_lossy().to_string(),
        source_install_dir: install_dir.clone(),
        binary_sha256,
        binary_size_bytes: binary_size,
        static_sha256: sha256_of_directory(&static_dst)?,
        has_binary: true,
        has_static: true,
        has_changelog,
        has_addon_seed,
        addon_seed_sha256,
        helpers,
        runtime_dependencies,
        exported_at: Utc::now().to_rfc3339(),
    };

    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("serialize manifest: {}", e))?;
    let manifest_path = stage.join("manifest.json");
    fs::write(&manifest_path, manifest_json)
        .map_err(|e| format!("write manifest: {}", e))?;
    if let Err(e) = sign_update_manifest(&manifest_path, &stage.join("manifest.sig")) {
        let _ = fs::remove_dir_all(&stage);
        return Err(e);
    }

    // 5. Tar it up
    let mut tar_command = Command::new("tar");
    let stage_parent = stage
        .parent()
        .ok_or_else(|| "staging directory has no parent".to_string())?;
    tar_command
        .arg("-czf")
        .arg(dest)
        .arg("-C")
        .arg(stage_parent)
        .arg(stage.file_name().unwrap());
    let tar_status = bounded_command_status(tar_command, Duration::from_secs(10 * 60));
    match tar_status {
        Ok(s) if s.success() => {
            let _ = fs::remove_dir_all(&stage);
            Ok(manifest)
        }
        Ok(s) => Err(format!("tar exited with {:?}", s.code())),
        Err(e) => Err(format!("failed to run tar: {}", e)),
    }
}

/// Result of an update import.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateResult {
    pub manifest: UpdateManifest,
    pub binary_swapped: bool,
    pub static_swapped: bool,
    pub changelog_saved: bool,
    pub backup_binary_path: String,
    pub backup_static_path: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PreviousVersionRecord {
    version: String,
    #[serde(default)]
    release_tag: String,
    commit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackResult {
    pub restored_version: Option<String>,
    pub backup_binary_path: String,
    pub backup_static_path: String,
    pub message: String,
}

fn previous_version_path() -> PathBuf {
    PathBuf::from(install_dir_for_static()).join("server-update-previous.json")
}

fn write_previous_version_record() {
    let record = PreviousVersionRecord {
        version: VERSION.to_string(),
        release_tag: release_tag().to_string(),
        commit: GIT_COMMIT.to_string(),
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(&record) {
        let path = previous_version_path();
        let tmp = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
        if fs::write(&tmp, bytes).is_ok() {
            let _ = fs::rename(tmp, path);
        }
    }
}

fn read_previous_version() -> Option<String> {
    let bytes = fs::read(previous_version_path()).ok()?;
    let record: PreviousVersionRecord = serde_json::from_slice(&bytes).ok()?;
    if !record.release_tag.is_empty() {
        Some(record.release_tag)
    } else if !record.version.is_empty() {
        Some(record.version)
    } else {
        None
    }
}

pub fn previous_version() -> Option<String> {
    read_previous_version()
}

fn cleanup_old_update_backups(exe: &Path, install_dir: &str, keep_timestamp: &str) {
    let Some(parent) = exe.parent() else { return; };
    let binary_prefix = format!("{}{}.bak.", exe.file_name().unwrap_or_default().to_string_lossy(), "");
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(&binary_prefix) && !name.ends_with(keep_timestamp) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    if let Ok(entries) = fs::read_dir(install_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("static.rollback.") && !name.ends_with(keep_timestamp) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}

/// The retained previous application: the newest `exe.bak.<timestamp>` that has a matching
/// `static.rollback.<timestamp>` directory.  Timestamps are compared numerically.  Entries that
/// are not backups, cannot be read, or have no matching static tree are skipped — a sibling such
/// as `server.env` must never hide a valid pair (before 0.1.13-rc.4, `?` on `strip_prefix`
/// returned as soon as it saw one, which is why Revert stayed disabled).
fn update_backup_pair(exe: &Path, install_dir: &str) -> Option<(PathBuf, PathBuf, String)> {
    let parent = exe.parent()?;
    let prefix = format!("{}.bak.", exe.file_name()?.to_string_lossy());
    let mut candidates = Vec::new();
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(_) => return None,
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(timestamp) = name.strip_prefix(&prefix) else {
            continue;
        };
        if timestamp.is_empty() || !timestamp.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let path = entry.path();
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {}
            _ => continue,
        }
        let Some(static_backup) = matching_static_backup(parent, install_dir, timestamp) else {
            continue;
        };
        candidates.push((timestamp.to_string(), path, static_backup));
    }
    candidates.sort_by(|a, b| backup_timestamp_order(&a.0, &b.0));
    candidates
        .pop()
        .map(|(timestamp, binary, static_backup)| (binary, static_backup, timestamp))
}

fn backup_timestamp_order(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<u128>(), b.parse::<u128>()) {
        (Ok(left), Ok(right)) => left.cmp(&right),
        _ => a.len().cmp(&b.len()).then_with(|| a.cmp(b)),
    }
}

/// Look beside the binary and in `install_dir` (they are the same directory on a normal install).
fn matching_static_backup(exe_parent: &Path, install_dir: &str, timestamp: &str) -> Option<PathBuf> {
    let name = format!("static.rollback.{timestamp}");
    for dir in [exe_parent.to_path_buf(), PathBuf::from(install_dir)] {
        let candidate = dir.join(&name);
        match fs::symlink_metadata(&candidate) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => return Some(candidate),
            _ => {}
        }
    }
    None
}

/// Return the one retained application backup, if a previous update exists.
pub fn rollback_available() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false; };
    update_backup_pair(&exe, &install_dir_for_static()).is_some()
}

/// Swap the currently installed application with the one retained by the last
/// successful update. The currently running version is retained as the new
/// rollback target, so the operation remains reversible once.
pub fn rollback_previous_update() -> Result<RollbackResult, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let install_dir = install_dir_for_static();
    let static_dir = static_dir_path();
    let (backup_binary, backup_static, old_timestamp) = update_backup_pair(&exe, &install_dir)
        .ok_or_else(|| "no previous application version is retained".to_string())?;
    let restored_version = read_previous_version();
    let timestamp = Utc::now().timestamp_nanos_opt().unwrap_or_else(|| Utc::now().timestamp_micros()).to_string();
    let current_binary = exe.with_extension(format!("rollback-current-{timestamp}"));
    let current_static = static_dir.with_file_name(format!("static.rollback-current-{timestamp}"));

    write_previous_version_record();
    fs::rename(&exe, &current_binary).map_err(|e| format!("stage current binary for rollback: {e}"))?;
    if let Err(error) = fs::rename(&static_dir, &current_static) {
        let _ = fs::rename(&current_binary, &exe);
        return Err(format!("stage current static files for rollback: {error}"));
    }
    if let Err(error) = fs::rename(&backup_binary, &exe) {
        let _ = fs::rename(&current_static, &static_dir);
        let _ = fs::rename(&current_binary, &exe);
        return Err(format!("restore previous binary: {error}"));
    }
    if let Err(error) = fs::rename(&backup_static, &static_dir) {
        let _ = fs::rename(&exe, &backup_binary);
        let _ = fs::rename(&current_binary, &exe);
        let _ = fs::rename(&current_static, &static_dir);
        return Err(format!("restore previous static files: {error}"));
    }
    let _ = republish_local_ca(&static_dir);

    // Keep the version we rolled back from as the sole rollback pair.
    let new_binary_backup = format!("{}.bak.{timestamp}", exe.to_string_lossy());
    let new_static_backup =
        PathBuf::from(&install_dir).join(format!("static.rollback.{timestamp}"));
    fs::rename(&current_binary, &new_binary_backup)
        .map_err(|e| format!("retain rolled-back binary: {e}"))?;
    fs::rename(&current_static, &new_static_backup)
        .map_err(|e| format!("retain rolled-back static files: {e}"))?;
    cleanup_old_update_backups(&exe, &install_dir, &timestamp);

    Ok(RollbackResult {
        restored_version,
        backup_binary_path: new_binary_backup,
        backup_static_path: new_static_backup.to_string_lossy().to_string(),
        message: format!("Restored the previous application version (backup {old_timestamp}). Service is restarting."),
    })
}

fn validate_archive_member_name(name: &str) -> Result<(), String> {
    let normalized = name.replace('\\', "/");
    if normalized.is_empty()
        || normalized.starts_with('/')
        || normalized.starts_with("//")
        || normalized.as_bytes().get(1) == Some(&b':')
        || normalized.chars().any(|c| c.is_control())
    {
        return Err(format!("unsafe archive member path: {name:?}"));
    }
    if normalized.split('/').any(|part| part == "..") {
        return Err(format!("archive member escapes staging directory: {name:?}"));
    }
    Ok(())
}

fn validate_archive_entry_type(kind: char) -> Result<(), String> {
    if matches!(kind, '-' | 'd') {
        Ok(())
    } else {
        Err(format!("archive contains unsupported special entry type: {kind}"))
    }
}

fn validate_update_archive(src: &Path) -> Result<(), String> {
    safe_archive::inspect_tar_gz(src)
        .map(|_| ())
        .map_err(|error| format!("unsafe archive: {error}"))
}

/// Apply an update bundle to this instance. The flow:
///   1. Extract to a staging dir
///   2. Verify manifest.json is present and valid
///   3. Verify manifest.sig against the pinned release public key
///   4. Verify the binary's SHA256 matches the manifest
///   5. Verify required runtime tooling is present
///   6. Validate the new binary runs: `./new_bin --version` should succeed
///   7. Back up the current binary and static/
///   8. Swap into place
///   9. Leave the .bak files in place for manual rollback
///  10. Schedule a restart
///
/// Returns the UpdateResult. The handler will restart the service after
/// returning success.
pub fn import_update_bundle(src: &Path, force_skip_rollback: bool) -> Result<UpdateResult, String> {
    if !src.exists() {
        return Err(format!("Source tarball not found: {}", src.display()));
    }

    let install_dir = install_dir_for_static();
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {}", e))?;
    let static_dir = static_dir_path();

    // 1. Extract to a staging dir inside the install dir (never /tmp).
    // install_dir is always a service-user-owned path, so files created
    // here are not world-readable. Fallback to a known-safe /var/tmp
    // location only if the install dir parent resolves to / (root filesystem).
    let stage = PathBuf::from(&install_dir)
                .join(format!(".signage-update-import-{}", Uuid::new_v4()));
    validate_update_archive(src)?;
    if let Err(error) = safe_archive::extract_tar_gz(src, &stage, 0) {
        let _ = fs::remove_dir_all(&stage);
        return Err(format!("safe archive extraction failed: {error}"));
    }

    // 2. Locate the extracted subdir
    let mut extracted = None;
    if let Ok(entries) = fs::read_dir(&stage) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                extracted = Some(entry.path());
                break;
            }
        }
    }
    let extracted = extracted.ok_or_else(|| "no extracted directory in tarball".to_string())?;

    // 3. Read & validate manifest
    let manifest_path = extracted.join("manifest.json");
    if !manifest_path.exists() {
        let _ = fs::remove_dir_all(&stage);
        return Err("bundle missing manifest.json — not a valid update bundle".to_string());
    }
    let manifest_bytes = read_bounded_file(&manifest_path, MAX_UPDATE_MANIFEST_BYTES)
        .map_err(|e| format!("read manifest: {}", e))?;
    let manifest: UpdateManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("parse manifest.json: {}", e))?;

    // The manifest signature is the release trust boundary. HTTPS and the
    // manifest's self-reported hashes only prove transport consistency; the
    // detached signature proves that an approved release key produced them.
    if let Err(e) = verify_update_manifest_signature(
        &manifest_path,
        &extracted.join("manifest.sig"),
        &update_verify_key_path(),
    ) {
        let _ = fs::remove_dir_all(&stage);
        return Err(format!("update bundle signature rejected: {e}"));
    }

    let actual_static_sha256 = sha256_of_directory(&extracted.join("static"))?;
    if actual_static_sha256 != manifest.static_sha256 {
        let _ = fs::remove_dir_all(&stage);
        return Err(format!(
            "static SHA256 mismatch: expected {}, got {}",
            manifest.static_sha256, actual_static_sha256
        ));
    }

    if manifest.has_addon_seed {
        let actual = sha256_of_directory(&extracted.join(ADDON_SEED_DIR))?;
        if actual != manifest.addon_seed_sha256 {
            let _ = fs::remove_dir_all(&stage);
            return Err(format!(
                "add-on seed SHA256 mismatch: expected {}, got {}",
                manifest.addon_seed_sha256, actual
            ));
        }
    }

    if let Err(e) = verify_bundle_helpers(&extracted, &manifest) {
        let _ = fs::remove_dir_all(&stage);
        return Err(e);
    }

    // 4. Verify binary SHA256
    let new_binary = extracted.join("signage");
    if !new_binary.exists() {
        let _ = fs::remove_dir_all(&stage);
        return Err("bundle missing `signage` binary".to_string());
    }
    let new_sha = sha256_of_file(&new_binary)?;
    if new_sha != manifest.binary_sha256 {
        let _ = fs::remove_dir_all(&stage);
        return Err(format!(
            "binary SHA256 mismatch: manifest says {}, file is {} — bundle may be corrupted",
            manifest.binary_sha256, new_sha
        ));
    }

    // 5. Verify runtime deps
    for bin in &manifest.runtime_dependencies.binaries {
        if !path_exists_in_path(bin) {
            let _ = fs::remove_dir_all(&stage);
            return Err(format!("required runtime dependency missing: {}", bin));
        }
    }

    // 6. Validate the new binary runs usefully
    let test = {
        let mut command = Command::new(&new_binary);
        command.arg("--version");
        bounded_command_status(command, Duration::from_secs(30))
    };
    match test {
        Ok(status) => {
            if !status.success() {
                let _ = fs::remove_dir_all(&stage);
                return Err(format!(
                    "new binary refused to run (--version failed): {}",
                    status
                ));
            }
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(format!("could not execute new binary: {}", e));
        }
    }

    // 7. Back up the current binary. (static backup is created on demand by
    // swap_static_atomic, which moves the existing static dir aside as
    // .rollback.<ts>; that path doubles as our rollback handle.)
    let ts = Utc::now()
        .timestamp_nanos_opt()
        .unwrap_or_else(|| Utc::now().timestamp_micros());
    let backup_binary_path = format!("{}.bak.{}", exe.to_string_lossy(), ts);
    let _ = fs::copy(&exe, &backup_binary_path);
    write_previous_version_record();

    // 8. Swap the binary (atomic rename of the temp file)
    let binary_swapped = match swap_binary(&new_binary, &exe) {
        Ok(()) => true,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(format!("failed to swap binary: {}", e));
        }
    };

    // 9. Atomic static swap (staged via .next.<ts>, old moved to .rollback.<ts>)
    let new_static = extracted.join("static");
    let mut static_swapped = false;
    let mut static_rollback_path: Option<PathBuf> = None;
    if new_static.exists() {
        match swap_static_atomic(
            &new_static,
            &static_dir,
            &["uploads", "backups", "screentra-cast-signage-ca.crt"],
            ts,
        ) {
            Ok(rollback_path) => {
                static_swapped = true;
                static_rollback_path = Some(rollback_path);
            }
            Err(e) => {
                let backup_binary = PathBuf::from(&backup_binary_path);
                if !force_skip_rollback {
                    // Auto-rollback the binary and any partially-staged state.
                    let backup_static_path = static_dir
                        .parent()
                        .map(|p| p.join(format!("static.rollback.{}", ts)))
                        .unwrap_or_else(|| {
                            PathBuf::from(format!("{}/static.rollback.{}", install_dir, ts))
                        });
                    let _ = restore_from_backup(
                        &backup_binary,
                        &backup_static_path,
                        &exe,
                        &static_dir,
                    );
                    let _ = fs::remove_dir_all(&stage);
                    write_last_update_failed(
                        &install_dir,
                        &manifest,
                        &format!("auto-rollback: {}", e),
                        &backup_binary_path,
                        &backup_static_path.to_string_lossy(),
                    );
                    return Err(format!("static swap failed (auto-rolled back): {}", e));
                } else {
                    let _ = fs::remove_dir_all(&stage);
                    return Err(format!(
                        "static swap failed (force=true, NOT rolled back): {}",
                        e
                    ));
                }
            }
        }

        // Republish local CA after static swap succeeds.
        if let Err(e) = republish_local_ca(&static_dir) {
            if !force_skip_rollback {
                // Restore both binary and static.
                let static_bak = static_rollback_path.clone().unwrap_or_else(|| {
                    PathBuf::from(format!("{}/static.bak.rollback.{}", install_dir, ts))
                });
                let _ = restore_from_backup(
                    &PathBuf::from(&backup_binary_path),
                    &static_bak,
                    &exe,
                    &static_dir,
                );
                let _ = fs::remove_dir_all(&stage);
                write_last_update_failed(
                    &install_dir,
                    &manifest,
                    &format!("auto-rollback: {}", e),
                    &backup_binary_path,
                    &static_bak.to_string_lossy(),
                );
                return Err(format!(
                    "local CA republish failed (auto-rolled back): {}",
                    e
                ));
            } else {
                let _ = fs::remove_dir_all(&stage);
                return Err(format!(
                    "local CA republish failed (force=true, NOT rolled back): {}",
                    e
                ));
            }
        }
    }

    let backup_static_path = static_rollback_path
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| format!("{}/static.bak.{}", install_dir, ts));

    // 9b. First-party add-on seed packages (verified above against the signed manifest).  Not fatal: the binary
    // and static tree are already in place, and the packages are seeded on the next start that finds them.
    if manifest.has_addon_seed {
        if let Err(e) = install_addon_seed(&extracted.join(ADDON_SEED_DIR), Path::new(&install_dir), ts) {
            log::warn!("update applied but the add-on seed packages were not installed: {e}");
        }
    }

    // 9c. Add-on helper executables (verified above against the signed manifest) go next to the binary, where
    // the provider supervisor and the service launcher look for them.  Not fatal for the same reason as 9b.
    if !manifest.helpers.is_empty() {
        if let Some(bin_dir) = exe.parent() {
            if let Err(e) = install_bundle_helpers(&extracted, &manifest, bin_dir) {
                log::warn!("update applied but the add-on helpers were not installed: {e}");
            }
        }
    }

    // 10. Save CHANGELOG.md if present and no install-dir one exists
    let changelog_saved = false;
    let new_changelog = extracted.join("CHANGELOG.md");
    if new_changelog.exists() {
        let dest = PathBuf::from(&install_dir).join("CHANGELOG.md");
        let _ = fs::copy(&new_changelog, &dest);
    }
    let _ = changelog_saved; // future: return whether we wrote a new one

    // 11. Cleanup staging
    let _ = fs::remove_dir_all(&stage);

    // Success — clear any prior failure marker. Keep .bak files for one
    // more success cycle so an admin can still rollback to "the one before
    // this one" by hand; if they want them gone, they can rm.
    clear_last_update_failed(&install_dir);
    cleanup_old_update_backups(&exe, &install_dir, &ts.to_string());

    Ok(UpdateResult {
        manifest,
        binary_swapped,
        static_swapped,
        changelog_saved,
        backup_binary_path,
        backup_static_path,
        message: "Update applied. Service is restarting.".to_string(),
    })
}

/// Atomic-ish binary swap: move the new binary into a temp path adjacent
/// to the current one, then rename it over the current binary. On Linux
/// this is atomic on the same filesystem.
fn swap_binary(new_binary: &Path, dst: &Path) -> Result<(), String> {
    let dir = dst
        .parent()
        .ok_or_else(|| "dst has no parent".to_string())?;
    fs::create_dir_all(dir).map_err(|e| format!("create binary dir: {}", e))?;
    let tmp_path = dir.join(format!("signage.new.{}", Utc::now().timestamp()));
    fs::copy(new_binary, &tmp_path).map_err(|e| format!("copy new binary to staging: {}", e))?;

    // Preserve permissions when the current binary exists. If this is the
    // first self-update after a manual install, or the running path was deleted
    // by a previous failed update, the destination may not exist; still install
    // the validated new binary with normal executable permissions.
    match fs::metadata(dst) {
        Ok(metadata) => {
            let _ = fs::set_permissions(&tmp_path, metadata.permissions());
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755));
            }
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("stat original: {}", e));
        }
    }

    fs::rename(&tmp_path, dst).map_err(|e| format!("rename into place: {}", e))?;
    Ok(())
}

/// Look up an executable in PATH.
fn path_exists_in_path(name: &str) -> bool {
    if let Some(paths) = std::env::var_os("PATH") {
        for path in std::env::split_paths(&paths) {
            let candidate = path.join(name);
            if candidate.is_file() {
                return true;
            }
        }
    }
    false
}

/// Republish this server's local CA after static asset updates.
///
/// Application Update bundles are code/assets only; they must not move CA trust
/// from the source server to the target. If the target has a local CA under the
/// TLS cert directory (or install-dir certs/), copy that public CA back to
/// static/install/screentra-cast-signage-ca.crt so clients fetch the CA that actually
/// signs this server's live certificate.
fn republish_local_ca(static_dir: &Path) -> Result<bool, String> {
    let cert_dir = std::env::var("SIGNAGE_TLS_CERT")
        .ok()
        .and_then(|p| PathBuf::from(p).parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from(install_dir_for_static()).join("certs"));
    let local_ca = cert_dir.join("screentra-cast-local-ca.crt");
    if !local_ca.exists() {
        return Ok(false);
    }
    let install_dir = static_dir.join("install");
    fs::create_dir_all(&install_dir).map_err(|e| format!("create static/install: {}", e))?;
    let published = install_dir.join("screentra-cast-signage-ca.crt");
    fs::copy(&local_ca, &published).map_err(|e| {
        format!(
            "copy {} to {}: {}",
            local_ca.display(),
            published.display(),
            e
        )
    })?;
    Ok(true)
}

/// Copy a directory and all its contents recursively. Best-effort.
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut file_count = 0usize;
    let mut total_bytes = 0u64;
    let mut scanned_entries = 0usize;
    copy_dir_recursive_bounded(
        src,
        dst,
        &mut file_count,
        &mut total_bytes,
        &mut scanned_entries,
        200_000,
        100_000,
        1024 * 1024 * 1024,
    )
}

fn copy_dir_recursive_bounded(
    src: &Path,
    dst: &Path,
    file_count: &mut usize,
    total_bytes: &mut u64,
    scanned_entries: &mut usize,
    maximum_entries: usize,
    maximum_files: usize,
    maximum_bytes: u64,
) -> std::io::Result<()> {
    if !src.exists() {
        return Ok(());
    }
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        *scanned_entries = scanned_entries.saturating_add(1);
        if *scanned_entries > maximum_entries {
            return Err(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                "recursive copy source exceeds its entry bound",
            ));
        }
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let metadata = fs::symlink_metadata(&from)?;
        if metadata.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "recursive copy source contains a symlink",
            ));
        }
        if metadata.is_dir() {
            copy_dir_recursive_bounded(
                &from,
                &to,
                file_count,
                total_bytes,
                scanned_entries,
                maximum_entries,
                maximum_files,
                maximum_bytes,
            )?;
        } else if metadata.is_file() {
            *file_count = file_count.saturating_add(1);
            *total_bytes = total_bytes.saturating_add(metadata.len());
            if *file_count > maximum_files || *total_bytes > maximum_bytes {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::FileTooLarge,
                    "recursive copy source exceeds its bounds",
                ));
            }
            fs::copy(&from, &to)?;
        } else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "recursive copy source contains an unsupported entry",
            ));
        }
    }
    Ok(())
}

/// Copy a directory recursively while skipping state/media/cert artifacts that
/// do not belong in application update bundles.
fn copy_dir_recursive_excluding(
    src: &Path,
    dst: &Path,
    skip_names: &[&str],
) -> std::io::Result<()> {
    let mut file_count = 0usize;
    let mut total_bytes = 0u64;
    let mut scanned_entries = 0usize;
    copy_dir_recursive_excluding_bounded(
        src,
        dst,
        skip_names,
        &mut file_count,
        &mut total_bytes,
        &mut scanned_entries,
        200_000,
        100_000,
        1024 * 1024 * 1024,
    )
}

fn copy_dir_recursive_excluding_bounded(
    src: &Path,
    dst: &Path,
    skip_names: &[&str],
    file_count: &mut usize,
    total_bytes: &mut u64,
    scanned_entries: &mut usize,
    maximum_entries: usize,
    maximum_files: usize,
    maximum_bytes: u64,
) -> std::io::Result<()> {
    if !src.exists() {
        return Ok(());
    }
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        *scanned_entries = scanned_entries.saturating_add(1);
        if *scanned_entries > maximum_entries {
            return Err(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                "recursive copy source exceeds its entry bound",
            ));
        }
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if skip_names.iter().any(|skip| *skip == name_str) {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let metadata = fs::symlink_metadata(&from)?;
        if metadata.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "recursive copy source contains a symlink",
            ));
        }
        if metadata.is_dir() {
            copy_dir_recursive_excluding_bounded(
                &from,
                &to,
                skip_names,
                file_count,
                total_bytes,
                scanned_entries,
                maximum_entries,
                maximum_files,
                maximum_bytes,
            )?;
        } else if metadata.is_file() {
            *file_count = file_count.saturating_add(1);
            *total_bytes = total_bytes.saturating_add(metadata.len());
            if *file_count > maximum_files || *total_bytes > maximum_bytes {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::FileTooLarge,
                    "recursive copy source exceeds its bounds",
                ));
            }
            fs::copy(&from, &to)?;
        } else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "recursive copy source contains an unsupported entry",
            ));
        }
    }
    Ok(())
}

/// Atomic-ish static swap: stage the merged new static as `.next.<ts>`,
/// carry over excluded state entries (uploads/, backups/, local CA) from
/// the live static, move the existing `static` aside as `.rollback.<ts>`,
/// then rename the staged dir into place.
fn swap_static_atomic(
    new_static_src: &Path,
    static_dir: &Path,
    skip_names: &[&str],
    timestamp: i64,
) -> Result<PathBuf, String> {
    let parent = static_dir
        .parent()
        .ok_or_else(|| "static dir has no parent".to_string())?;
    let staged = parent.join(format!("static.next.{}", timestamp));
    let rollback = parent.join(format!("static.rollback.{}", timestamp));

    fs::create_dir_all(&staged)
        .map_err(|e| format!("create staged dir {}: {}", staged.display(), e))?;

    // Step 1: stage the new app files into .next.<ts>
    if new_static_src.exists() {
        copy_dir_recursive_excluding(new_static_src, &staged, skip_names)
            .map_err(|e| format!("stage new static into {}: {}", staged.display(), e))?;
    }

    // Step 2: carry over excluded state entries from the live static. We
    // do this *before* moving the live static aside so we don't need to
    // handle a half-merged state if copy fails. If skip_names is empty
    // or the source static doesn't exist, this loop is a no-op.
    if static_dir.exists() {
        const MAX_STATIC_TOP_LEVEL_ENTRIES: usize = 100_000;
        if let Ok(entries) = fs::read_dir(static_dir) {
            for (scanned_entries, entry) in entries.flatten().enumerate() {
                if scanned_entries >= MAX_STATIC_TOP_LEVEL_ENTRIES {
                    let _ = fs::remove_dir_all(&staged);
                    return Err("live static directory contains too many entries".to_string());
                }
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if !skip_names.iter().any(|skip| *skip == name_str) {
                    continue;
                }
                let from = entry.path();
                let to = staged.join(&name);
                let metadata = fs::symlink_metadata(&from)
                    .map_err(|e| format!("stat {}: {}", from.display(), e))?;
                if metadata.file_type().is_symlink() {
                    let _ = fs::remove_dir_all(&staged);
                    return Err(format!("live static contains symlink: {}", from.display()));
                }
                if metadata.is_dir() {
                    copy_dir_recursive(&from, &to).map_err(|e| {
                        format!("carry over {} to {}: {}", from.display(), to.display(), e)
                    })?;
                } else if metadata.is_file() {
                    fs::copy(&from, &to).map_err(|e| {
                        format!("carry over {} to {}: {}", from.display(), to.display(), e)
                    })?;
                } else {
                    let _ = fs::remove_dir_all(&staged);
                    return Err(format!(
                        "live static contains unsupported entry: {}",
                        from.display()
                    ));
                }
            }
        }
    }

    // Step 3: move existing static aside.
    if static_dir.exists() {
        fs::rename(static_dir, &rollback).map_err(|e| {
            let _ = fs::remove_dir_all(&staged);
            format!(
                "move existing static {} to rollback {}: {}",
                static_dir.display(),
                rollback.display(),
                e
            )
        })?;
    }

    // Step 4: promote staged.
    if let Err(e) = fs::rename(&staged, static_dir) {
        if rollback.exists() {
            let _ = fs::rename(&rollback, static_dir);
        }
        let _ = fs::remove_dir_all(&staged);
        return Err(format!(
            "promote staged {} to {}: {}",
            staged.display(),
            static_dir.display(),
            e
        ));
    }
    Ok(rollback)
}

/// Restore both binary and static from the per-update backups.
fn restore_from_backup(
    backup_binary: &Path,
    backup_static: &Path,
    live_binary: &Path,
    static_dir: &Path,
) -> Result<bool, String> {
    let mut restored = false;
    if backup_binary.exists() {
        fs::copy(backup_binary, live_binary)
            .map_err(|e| format!("restore binary from {}: {}", backup_binary.display(), e))?;
        let _ = fs::remove_file(backup_binary);
        restored = true;
    }
    if backup_static.exists() {
        if static_dir.exists() {
            let _ = fs::remove_dir_all(static_dir);
        }
        if let Err(e) = fs::rename(backup_static, static_dir) {
            return Err(format!(
                "restore static from {}: {}",
                backup_static.display(),
                e
            ));
        }
        restored = true;
    }
    Ok(restored)
}

/// Marker written when an update fails mid-flight and gets auto-rolled back.
fn write_last_update_failed(
    install_dir: &str,
    manifest: &UpdateManifest,
    error: &str,
    backup_binary: &str,
    backup_static: &str,
) {
    let payload = serde_json::json!({
        "timestamp": chrono::Utc::now().to_rfc3339(),
        "git_commit": manifest.git_commit,
        "version": manifest.version,
        "error": error,
        "backup_binary": backup_binary,
        "backup_static": backup_static,
    });
    let path = std::path::PathBuf::from(install_dir).join("LAST_UPDATE_FAILED.json");
    if let Ok(s) = serde_json::to_string_pretty(&payload) {
        let _ = fs::write(&path, s);
    }
}

pub fn clear_last_update_failed(install_dir: &str) {
    let path = std::path::PathBuf::from(install_dir).join("LAST_UPDATE_FAILED.json");
    let _ = fs::remove_file(&path);
}

pub fn read_last_update_failed(install_dir: &str) -> Option<serde_json::Value> {
    let path = std::path::PathBuf::from(install_dir).join("LAST_UPDATE_FAILED.json");
    let bytes = read_bounded_file(&path, MAX_LAST_UPDATE_FAILED_BYTES).ok()?;
    serde_json::from_slice::<serde_json::Value>(&bytes).ok()
}

#[cfg(test)]
mod update_swap_tests {
    use super::*;

    #[test]
    fn bounded_command_stdout_limits_capture() {
        let mut small = Command::new("printf");
        small.arg("small");
        let (status, output) = bounded_command_stdout(small, 16).expect("small output should pass");
        assert!(status.success());
        assert_eq!(output, b"small");

        let mut oversized = Command::new("yes");
        oversized.arg("x");
        let error = bounded_command_stdout(oversized, 1024).expect_err("oversized output should fail");
        assert!(error.contains("exceeded 1024 bytes"));
    }

    #[test]
    fn bounded_command_status_terminates_timed_out_process() {
        let mut command = Command::new("python3");
        command.args(["-c", "import time; time.sleep(5)"]);
        let error = bounded_command_status(command, Duration::from_millis(50))
            .expect_err("timed-out command should be terminated");
        assert!(error.contains("command exceeded its timeout"));
    }

    #[test]
    fn directory_hash_listing_bounds_scanned_entries() {
        let root = std::env::temp_dir().join(format!("screentra-directory-entry-limit-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(root.join("empty-a")).unwrap();
        fs::create_dir_all(root.join("empty-b")).unwrap();
        fs::create_dir_all(root.join("empty-c")).unwrap();
        let mut files = Vec::new();
        let mut total_bytes = 0u64;
        let mut scanned_entries = 0usize;
        let result = collect_directory_files(
            &root,
            &root,
            &mut files,
            &mut total_bytes,
            &mut scanned_entries,
            2,
            1024,
            1024,
        );
        assert!(result
            .unwrap_err()
            .contains("directory contains too many entries"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn recursive_copy_bounds_scanned_directory_entries() {
        let root = std::env::temp_dir().join(format!("screentra-copy-entry-limit-{}", Uuid::new_v4()));
        let src = root.join("src");
        fs::create_dir_all(src.join("empty-a")).unwrap();
        fs::create_dir_all(src.join("empty-b")).unwrap();
        fs::create_dir_all(src.join("empty-c")).unwrap();
        let dst = root.join("dst");
        let mut file_count = 0usize;
        let mut total_bytes = 0u64;
        let mut scanned_entries = 0usize;
        let result = copy_dir_recursive_bounded(
            &src,
            &dst,
            &mut file_count,
            &mut total_bytes,
            &mut scanned_entries,
            2,
            1024,
            1024,
        );
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("recursive copy source exceeds its entry bound"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn backup_index_copy_bounds_scanned_entries() {
        let root = std::env::temp_dir().join(format!("screentra-backup-entry-limit-{}", Uuid::new_v4()));
        let src = root.join("src");
        let dst = root.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("a.json"), b"a").unwrap();
        fs::write(src.join("b.json"), b"b").unwrap();
        fs::write(src.join("c.json"), b"c").unwrap();
        let error = copy_backup_index_entries_bounded(&src, &dst, 2).unwrap_err();
        assert!(error.contains("backup directory contains too many entries"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bounded_file_reader_rejects_oversized_files() {
        let path = std::env::temp_dir().join(format!("screentra-version-bound-{}", Uuid::new_v4()));
        fs::write(&path, vec![b'x'; 17]).unwrap();
        assert!(read_bounded_file(&path, 16).is_err());
        assert_eq!(read_bounded_file(&path, 17).unwrap().len(), 17);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn archive_member_validation_rejects_traversal_and_absolute_paths() {
        assert!(validate_archive_member_name("bundle/static/index.html").is_ok());
        assert!(validate_archive_member_name("bundle/../outside").is_err());
        assert!(validate_archive_member_name("/etc/screentra-cast.env").is_err());
        assert!(validate_archive_member_name("bundle\\..\\outside").is_err());
    }

    #[test]
    fn archive_member_validation_rejects_special_file_types() {
        assert!(validate_archive_entry_type('-').is_ok());
        assert!(validate_archive_entry_type('d').is_ok());
        assert!(validate_archive_entry_type('l').is_err());
        assert!(validate_archive_entry_type('h').is_err());
        assert!(validate_archive_entry_type('p').is_err());
    }

    #[test]
    fn update_manifest_signature_is_required() {
        let root = std::env::temp_dir().join(format!(
            "ripley-update-signature-required-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(&root).unwrap();
        let manifest = root.join("manifest.json");
        let signature = root.join("manifest.sig");
        fs::write(&manifest, b"{}\n").unwrap();
        let missing_key = root.join("missing.pub");
        assert!(verify_update_manifest_signature(&manifest, &signature, &missing_key).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn update_manifest_signature_round_trip_rejects_tampering() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let root = std::env::temp_dir().join(format!(
            "ripley-update-signature-roundtrip-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(&root).unwrap();
        let key = root.join("signing.key");
        let public_key = root.join("signing.pub");
        let manifest = root.join("manifest.json");
        let signature = root.join("manifest.sig");
        assert!(Command::new("openssl")
            .args(["genpkey", "-algorithm", "Ed25519", "-out"])
            .arg(&key)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("openssl")
            .args(["pkey", "-in"])
            .arg(&key)
            .args(["-pubout", "-out"])
            .arg(&public_key)
            .status()
            .unwrap()
            .success());
        fs::write(&manifest, b"{\"version\":\"test\"}\n").unwrap();
        let previous = std::env::var_os("SCREENTRA_CAST_UPDATE_SIGNING_KEY");
        unsafe {
            std::env::set_var("SCREENTRA_CAST_UPDATE_SIGNING_KEY", &key);
        }
        sign_update_manifest(&manifest, &signature).unwrap();
        verify_update_manifest_signature(&manifest, &signature, &public_key).unwrap();
        fs::write(&manifest, b"{\"version\":\"tampered\"}\n").unwrap();
        assert!(verify_update_manifest_signature(&manifest, &signature, &public_key).is_err());
        if let Some(value) = previous {
            unsafe {
                std::env::set_var("SCREENTRA_CAST_UPDATE_SIGNING_KEY", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SCREENTRA_CAST_UPDATE_SIGNING_KEY");
            }
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn exported_update_bundle_contains_detached_manifest_signature() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let root = std::env::temp_dir().join(format!(
            "ripley-update-export-signature-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(&root).unwrap();
        let key = root.join("signing.key");
        let dest = root.join("update.tar.gz");
        assert!(Command::new("openssl")
            .args(["genpkey", "-algorithm", "Ed25519", "-out"])
            .arg(&key)
            .status()
            .unwrap()
            .success());
        let old_key = std::env::var_os("SCREENTRA_CAST_UPDATE_SIGNING_KEY");
        let old_static = std::env::var_os("SIGNAGE_STATIC_DIR");
        unsafe {
            std::env::set_var("SCREENTRA_CAST_UPDATE_SIGNING_KEY", &key);
            std::env::set_var(
                "SIGNAGE_STATIC_DIR",
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("static"),
            );
        }
        export_update_bundle(&dest).unwrap();
        let listing = Command::new("tar")
            .args(["-tzf"])
            .arg(&dest)
            .output()
            .unwrap();
        assert!(listing.status.success());
        assert!(String::from_utf8_lossy(&listing.stdout)
            .lines()
            .any(|name| name.ends_with("/manifest.sig")));
        if let Some(value) = old_key {
            unsafe { std::env::set_var("SCREENTRA_CAST_UPDATE_SIGNING_KEY", value); }
        } else {
            unsafe { std::env::remove_var("SCREENTRA_CAST_UPDATE_SIGNING_KEY"); }
        }
        if let Some(value) = old_static {
            unsafe { std::env::set_var("SIGNAGE_STATIC_DIR", value); }
        } else {
            unsafe { std::env::remove_var("SIGNAGE_STATIC_DIR"); }
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn swap_binary_allows_missing_original() {
        let root = std::env::temp_dir().join(format!(
            "ripley-swap-missing-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(&root).unwrap();
        let new_binary = root.join("new-signage");
        let dst = root.join("bin").join("signage");
        fs::write(&new_binary, b"new binary").unwrap();
        swap_binary(&new_binary, &dst).expect("swap should create missing dst parent and binary");
        assert_eq!(fs::read(&dst).unwrap(), b"new binary");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn swap_binary_replaces_existing_original() {
        let root = std::env::temp_dir().join(format!(
            "ripley-swap-existing-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(&root).unwrap();
        let new_binary = root.join("new-signage");
        let dst = root.join("signage");
        fs::write(&new_binary, b"new binary").unwrap();
        fs::write(&dst, b"old binary").unwrap();
        swap_binary(&new_binary, &dst).expect("swap should replace existing binary");
        assert_eq!(fs::read(&dst).unwrap(), b"new binary");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn static_copy_skips_published_ca_file() {
        let root = std::env::temp_dir().join(format!(
            "ripley-copy-skip-ca-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let src = root.join("src");
        let dst = root.join("dst");
        fs::create_dir_all(src.join("install")).unwrap();
        fs::write(src.join("app.js"), b"app").unwrap();
        fs::write(
            src.join("install").join("screentra-cast-signage-ca.crt"),
            b"source-ca",
        )
        .unwrap();
        copy_dir_recursive_excluding(&src, &dst, &["screentra-cast-signage-ca.crt"]).unwrap();
        assert_eq!(fs::read(dst.join("app.js")).unwrap(), b"app");
        assert!(!dst.join("install").join("screentra-cast-signage-ca.crt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn republish_local_ca_restores_target_ca_after_static_copy() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let root = std::env::temp_dir().join(format!(
            "ripley-republish-ca-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let certs = root.join("certs");
        let static_dir = root.join("static");
        fs::create_dir_all(&certs).unwrap();
        fs::create_dir_all(static_dir.join("install")).unwrap();
        fs::write(certs.join("screentra-cast-local-ca.crt"), b"target-local-ca").unwrap();
        fs::write(
            static_dir.join("install").join("screentra-cast-signage-ca.crt"),
            b"stale-source-ca",
        )
        .unwrap();
        let old = std::env::var("SIGNAGE_TLS_CERT").ok();
        unsafe {
            std::env::set_var("SIGNAGE_TLS_CERT", certs.join("signage-server.crt"));
        }
        republish_local_ca(&static_dir).unwrap();
        if let Some(v) = old {
            unsafe {
                std::env::set_var("SIGNAGE_TLS_CERT", v);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_TLS_CERT");
            }
        }
        assert_eq!(
            fs::read(static_dir.join("install").join("screentra-cast-signage-ca.crt")).unwrap(),
            b"target-local-ca"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn manifests_without_addon_seed_fields_still_parse() {
        // A 0.1.10 bundle manifest (no add-on seed fields) must still be accepted by a 0.1.12 updater.
        let mut value = serde_json::to_value(sample_manifest_for_seed_test()).unwrap();
        value.as_object_mut().unwrap().remove("has_addon_seed");
        value.as_object_mut().unwrap().remove("addon_seed_sha256");
        let parsed: UpdateManifest = serde_json::from_value(value).unwrap();
        assert!(!parsed.has_addon_seed);
        assert!(parsed.addon_seed_sha256.is_empty());
    }

    fn sample_manifest_for_seed_test() -> UpdateManifest {
        UpdateManifest {
            version: "0.1.12".into(),
            pkg_name: "screentra-cast".into(),
            build_time: String::new(),
            git_commit: String::new(),
            release_tag: String::new(),
            source_binary_path: String::new(),
            source_install_dir: String::new(),
            binary_sha256: String::new(),
            binary_size_bytes: 0,
            static_sha256: String::new(),
            has_binary: true,
            has_static: true,
            has_changelog: false,
            has_addon_seed: true,
            addon_seed_sha256: "ab".into(),
            helpers: Default::default(),
            runtime_dependencies: RuntimeDeps::default(),
            exported_at: String::new(),
        }
    }

    #[test]
    fn addon_helpers_are_staged_verified_and_installed_next_to_the_binary() {
        let root = std::env::temp_dir().join(format!("helper-stage-{}", Uuid::new_v4()));
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        // The provider helper is required.
        assert!(stage_addon_helpers(&src, &root.join("empty")).is_err());
        fs::write(src.join("screentra-addon-host"), b"host-bin").unwrap();
        fs::write(src.join("other-tool"), b"ignored").unwrap();
        let extracted = root.join("bundle");
        let helpers = stage_addon_helpers(&src, &extracted.join(HELPERS_DIR)).unwrap();
        assert_eq!(helpers.keys().cloned().collect::<Vec<_>>(), vec!["screentra-addon-host".to_string()]);
        assert!(!extracted.join(HELPERS_DIR).join("other-tool").exists());
        let mut m = sample_manifest_for_seed_test();
        m.helpers = helpers;
        verify_bundle_helpers(&extracted, &m).unwrap();
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        install_bundle_helpers(&extracted, &m, &bin).unwrap();
        assert_eq!(fs::read(bin.join("screentra-addon-host")).unwrap(), b"host-bin");
        // Tampered contents and unknown names are refused.
        fs::write(extracted.join(HELPERS_DIR).join("screentra-addon-host"), b"evil").unwrap();
        assert!(verify_bundle_helpers(&extracted, &m).is_err());
        let mut m2 = sample_manifest_for_seed_test();
        m2.helpers.insert("sh".into(), "00".into());
        assert!(verify_bundle_helpers(&extracted, &m2).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn addon_seed_is_staged_from_scpkg_files_only_and_installed_by_rename() {
        let root = std::env::temp_dir().join(format!("seed-stage-{}", Uuid::new_v4()));
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        // An empty source is refused: a release that asked for seeds must not ship without them.
        assert!(stage_addon_seed(&src, &root.join("empty")).is_err());
        fs::write(src.join("screentra.weather-0.1.12.scpkg"), b"pkg-a").unwrap();
        fs::write(src.join("screentra.traffic-0.1.12.scpkg"), b"pkg-b").unwrap();
        fs::write(src.join("notes.txt"), b"ignored").unwrap();
        let staged = root.join("stage/addon-seed");
        stage_addon_seed(&src, &staged).unwrap();
        let mut names: Vec<String> = fs::read_dir(&staged).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, vec!["screentra.traffic-0.1.12.scpkg", "screentra.weather-0.1.12.scpkg"]);
        let install = root.join("install");
        fs::create_dir_all(install.join(ADDON_SEED_DIR)).unwrap();
        fs::write(install.join(ADDON_SEED_DIR).join("screentra.weather-0.1.10.scpkg"), b"old").unwrap();
        install_addon_seed(&staged, &install, 7).unwrap();
        let mut now: Vec<String> = fs::read_dir(install.join(ADDON_SEED_DIR)).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        now.sort();
        assert_eq!(now, names, "the old seed set is replaced, not merged");
        assert!(!install.join(format!("{ADDON_SEED_DIR}.old.7")).exists());
        assert_eq!(sha256_of_directory(&staged).unwrap(), sha256_of_directory(&install.join(ADDON_SEED_DIR)).unwrap());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn swap_static_atomic_replaces_existing_and_keeps_rollback() {
        let root = std::env::temp_dir().join(format!(
            "ripley-static-atomic-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let new_static = root.join("new_static");
        let static_dir = root.join("static");
        fs::create_dir_all(new_static.join("css")).unwrap();
        fs::write(new_static.join("css/app.css"), b"new-css").unwrap();
        fs::write(new_static.join("index.html"), b"<html>new</html>").unwrap();
        fs::create_dir_all(static_dir.join("uploads")).unwrap();
        fs::write(static_dir.join("old.html"), b"<html>old</html>").unwrap();
        fs::write(static_dir.join("uploads/img.png"), b"keep").unwrap();
        // The caller supplies the update timestamp so the rollback handle is
        // deterministic and can be restored if a later update step fails.
        let rollback = swap_static_atomic(&new_static, &static_dir, &["uploads"], 4242)
            .expect("swap ok");
        assert_eq!(rollback, root.join("static.rollback.4242"));
        assert_eq!(
            fs::read(static_dir.join("css/app.css")).unwrap(),
            b"new-css"
        );
        assert_eq!(
            fs::read(static_dir.join("index.html")).unwrap(),
            b"<html>new</html>"
        );
        // uploads preserved (carried over to new static)
        assert_eq!(
            fs::read(static_dir.join("uploads/img.png")).unwrap(),
            b"keep"
        );
        // rollback exists and has old html
        let mut rollback_path: Option<std::path::PathBuf> = None;
        if let Ok(entries) = fs::read_dir(&root) {
            for e in entries.flatten() {
                let s = e.file_name().to_string_lossy().to_string();
                if s.starts_with("static.rollback.") {
                    rollback_path = Some(e.path());
                    break;
                }
            }
        }
        let rollback = rollback_path.expect("rollback dir exists");
        assert_eq!(
            fs::read(rollback.join("old.html")).unwrap(),
            b"<html>old</html>"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_from_backup_restores_binary_and_static() {
        let root = std::env::temp_dir().join(format!(
            "ripley-restore-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let install = root.join("install");
        let bin_dir = install.join("target").join("release");
        fs::create_dir_all(&bin_dir).unwrap();
        let live = bin_dir.join("signage");
        let bak = install.join("target/release/signage.bak.42");
        fs::write(&live, b"NEW-BROKEN").unwrap();
        fs::write(&bak, b"OLD-GOOD").unwrap();
        // set up static scenario
        let static_dir = install.join("static");
        let bak_static = install.join("static.rollback.42");
        fs::create_dir_all(&static_dir).unwrap();
        fs::write(static_dir.join("static-marker.txt"), b"new-static").unwrap();
        fs::create_dir_all(&bak_static).unwrap();
        fs::write(bak_static.join("static-marker.txt"), b"old-static").unwrap();
        let restored =
            restore_from_backup(&bak, &bak_static, &live, &static_dir).expect("restore ok");
        assert!(restored);
        assert_eq!(fs::read(&live).unwrap(), b"OLD-GOOD");
        assert_eq!(
            fs::read(static_dir.join("static-marker.txt")).unwrap(),
            b"old-static"
        );
        assert!(!bak.exists(), "binary bak should be removed");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn last_update_failed_round_trip() {
        let root = std::env::temp_dir().join(format!(
            "ripley-lastfail-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(&root).unwrap();
        let install_str = root.to_string_lossy().to_string();
        assert!(read_last_update_failed(&install_str).is_none());
        let m = UpdateManifest {
            version: "0.3.0".to_string(),
            pkg_name: "signage".to_string(),
            build_time: chrono::Utc::now().to_rfc3339(),
            git_commit: "abc1234".to_string(),
            release_tag: String::new(),
            source_binary_path: "/tmp/x".to_string(),
            source_install_dir: "/tmp/y".to_string(),
            binary_sha256: "deadbeef".to_string(),
            binary_size_bytes: 100,
            static_sha256: "deadbeef".to_string(),
            has_binary: true,
            has_static: true,
            has_changelog: false,
            has_addon_seed: false,
            addon_seed_sha256: String::new(),
            helpers: Default::default(),
            runtime_dependencies: RuntimeDeps::default(),
            exported_at: chrono::Utc::now().to_rfc3339(),
        };
        write_last_update_failed(
            &install_str,
            &m,
            "static swap failed",
            "/tmp/a.bak",
            "/tmp/static.bak",
        );
        let v = read_last_update_failed(&install_str).expect("present after write");
        assert_eq!(v["git_commit"], "abc1234");
        assert_eq!(v["error"], "static swap failed");
        clear_last_update_failed(&install_str);
        assert!(read_last_update_failed(&install_str).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn semver_precedence_includes_the_prerelease_part() {
        let v = |s: &str| SemVer::parse(s).unwrap();
        assert!(v("0.1.13-rc.2") < v("0.1.13-rc.3"));
        assert!(v("v0.1.13-rc.3") < v("0.1.13"));
        assert!(v("0.1.13-rc.9") < v("0.1.13-rc.10"), "numeric identifiers compare as numbers");
        assert!(v("0.1.13-rc.3") < v("0.1.13-rc.3.1"), "a shorter prefix is lower");
        assert!(v("0.1.13-alpha") < v("0.1.13-rc.1"));
        assert!(v("0.1.13-1") < v("0.1.13-rc"), "numeric identifiers rank below text");
        assert!(v("0.1.12") < v("0.1.13-rc.1"));
        assert!(v("0.1.13") < v("0.2.0-rc.1"));
        assert_eq!(v("0.1.13-rc.3+build.5"), v("0.1.13-rc.3"));
        assert!(SemVer::parse("0.1").is_none() && SemVer::parse("0.1.x").is_none() && SemVer::parse("1.2.3.4").is_none());
        assert!(SemVer::parse("1.2.3-").is_none() && SemVer::parse("1.2.3-a..b").is_none());
        assert_eq!(is_newer_release_than("v0.1.13-rc.3", "0.1.13-rc.2"), Some(true));
        assert_eq!(is_newer_release_than("v0.1.13-rc.2", "0.1.13"), Some(false));
        assert_eq!(is_newer_release_than("nightly", "0.1.13"), None);
    }

    #[test]
    fn release_tag_file_matches_the_cargo_version() {
        let tag = SemVer::parse(release_tag()).expect("release-tag.txt must hold a semver tag such as v0.1.13-rc.3");
        let cargo = SemVer::parse(VERSION).unwrap();
        assert_eq!((tag.major, tag.minor, tag.patch), (cargo.major, cargo.minor, cargo.patch));
        assert!(release_tag().starts_with('v'));
        assert_eq!(installed_release(), tag);
    }

    #[test]
    fn restart_uses_the_exit_path_only_when_systemd_confirms_it() {
        let supervised = ServiceSupervision::parse("MainPID=4242\nRestart=on-failure\nRestartForceExitStatus=\n");
        assert_eq!(supervised.main_pid, Some(4242));
        assert!(supervised.restarts_on_exit_code());
        // The unit shipped by older installers (Restart=on-failure) and the new one (forced status 75) both qualify.
        assert_eq!(choose_restart_plan("system", Some(&supervised), 4242), RestartPlan::SupervisorExit);
        let forced = ServiceSupervision::parse("MainPID=7\nRestart=no\nRestartForceExitStatus=75\n");
        assert_eq!(choose_restart_plan("system", Some(&forced), 7), RestartPlan::SupervisorExit);
        // A different main pid (a dev run beside the unit), no restart policy, or no systemd answer: never exit.
        assert_eq!(choose_restart_plan("system", Some(&supervised), 1), RestartPlan::SudoSystemctl);
        let unrestarted = ServiceSupervision::parse("MainPID=7\nRestart=no\nRestartForceExitStatus=\n");
        assert_eq!(choose_restart_plan("system", Some(&unrestarted), 7), RestartPlan::SudoSystemctl);
        assert_eq!(choose_restart_plan("system", None, 7), RestartPlan::SudoSystemctl);
        assert_eq!(choose_restart_plan("user", None, 7), RestartPlan::UserSystemctl);
        assert_eq!(RESTART_EXIT_CODE, 75);
    }

    fn write_exe_tree(root: &Path, name: &str) -> PathBuf {
        fs::create_dir_all(root).unwrap();
        let exe = root.join(name);
        fs::write(&exe, b"current").unwrap();
        exe
    }

    fn write_pair(root: &Path, name: &str, timestamp: &str, body: &[u8]) {
        fs::write(root.join(format!("{name}.bak.{timestamp}")), body).unwrap();
        fs::create_dir_all(root.join(format!("static.rollback.{timestamp}"))).unwrap();
        fs::write(root.join(format!("static.rollback.{timestamp}")).join("index.html"), b"ok").unwrap();
    }

    #[test]
    fn update_backup_pair_skips_non_bak_entries_and_picks_the_newest_complete_pair() {
        let root = std::env::temp_dir().join(format!("screentra-backup-pair-{}", Uuid::new_v4()));
        let exe = write_exe_tree(&root, "screentra-cast-server");
        // Names that sort before the .bak. prefix — the pre-rc.4 `?` returned on the first of these.
        for name in ["CHANGELOG.md", "addon-seed", "certs", "server.env", "server-update-status.json", "static"] {
            let path = root.join(name);
            if name == "certs" || name == "addon-seed" || name == "static" {
                fs::create_dir_all(&path).unwrap();
            } else {
                fs::write(&path, b"x").unwrap();
            }
        }
        write_pair(&root, "screentra-cast-server", "2", b"old");
        write_pair(&root, "screentra-cast-server", "10", b"newest"); // numeric 10 > 2; string sort would pick "2"
        write_pair(&root, "screentra-cast-server", "3", b"mid");
        // Incomplete / invalid leftovers must not win or abort the scan.
        fs::write(root.join("screentra-cast-server.bak.50"), b"no static").unwrap();
        fs::create_dir_all(root.join("static.rollback.99")).unwrap(); // no matching binary
        fs::create_dir_all(root.join("screentra-cast-server.bak.11")).unwrap(); // bak path is a directory
        fs::write(root.join("screentra-cast-server.bak."), b"empty timestamp").unwrap();
        fs::write(root.join("screentra-cast-server.bak.abc"), b"not digits").unwrap();
        fs::write(root.join("screentra-cast-server.bak.4"), b"static is a file").unwrap();
        fs::write(root.join("static.rollback.4"), b"file").unwrap();

        let (binary, static_backup, timestamp) =
            update_backup_pair(&exe, root.to_str().unwrap()).expect("a complete pair must be found");
        assert_eq!(timestamp, "10");
        assert_eq!(binary, root.join("screentra-cast-server.bak.10"));
        assert_eq!(static_backup, root.join("static.rollback.10"));
        assert!(fs::read(&binary).unwrap() == b"newest");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn update_backup_pair_finds_the_static_tree_beside_the_binary_or_in_install_dir() {
        let root = std::env::temp_dir().join(format!("screentra-backup-pair-split-{}", Uuid::new_v4()));
        let bin_dir = root.join("bin");
        let install_dir = root.join("install");
        let exe = write_exe_tree(&bin_dir, "screentra-cast-server");
        fs::create_dir_all(&install_dir).unwrap();
        fs::write(bin_dir.join("screentra-cast-server.bak.7"), b"prev").unwrap();
        fs::create_dir_all(install_dir.join("static.rollback.7")).unwrap();
        let (binary, static_backup, timestamp) =
            update_backup_pair(&exe, install_dir.to_str().unwrap()).expect("pair across the two directories");
        assert_eq!(timestamp, "7");
        assert_eq!(binary, bin_dir.join("screentra-cast-server.bak.7"));
        assert_eq!(static_backup, install_dir.join("static.rollback.7"));

        // No complete pair: missing static tree.
        let _ = fs::remove_dir_all(install_dir.join("static.rollback.7"));
        assert!(update_backup_pair(&exe, install_dir.to_str().unwrap()).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn previous_version_prefers_the_release_tag_and_accepts_legacy_records() {
        let root = std::env::temp_dir().join(format!("screentra-prev-version-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        // The production helper writes under install_dir_for_static(); test the record shape directly.
        let legacy = serde_json::json!({"version": "0.1.13", "commit": "abc"});
        let modern = serde_json::json!({"version": "0.1.13", "release_tag": "v0.1.13-rc.3", "commit": "def"});
        let parse = |v: serde_json::Value| {
            let record: PreviousVersionRecord = serde_json::from_value(v).unwrap();
            if !record.release_tag.is_empty() {
                record.release_tag
            } else {
                record.version
            }
        };
        assert_eq!(parse(legacy), "0.1.13");
        assert_eq!(parse(modern), "v0.1.13-rc.3");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn process_uptime_is_distinct_from_machine_uptime() {
        mark_process_start();
        let process = process_uptime_seconds();
        let machine = uptime_seconds();
        assert!(process < 86_400, "a test process should not report a full day of uptime, got {process}");
        // On Linux the machine has almost certainly been up longer than this process.
        if machine > 0 {
            assert!(machine >= process);
        }
    }

}
