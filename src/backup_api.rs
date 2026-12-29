use crate::models::Backup;
use crate::safe_archive;
use crate::version::configured_service;
use axum::{
    extract::{Json, Multipart, Path, Query, State},
    http::{Response, StatusCode},
    response::Json as AxumJson,
};
use chrono::Utc;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path as StdPath, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use uuid::Uuid;

const MAX_BACKUP_UPLOAD_BYTES: u64 = 1 << 30;

#[derive(Clone)]
pub enum BackupMetadataRepository {
    Postgres(std::sync::Arc<crate::postgres::PostgresStore>),
}

pub type AppState = BackupMetadataRepository;

impl BackupMetadataRepository {
    async fn list_backups(&self) -> Result<Vec<Backup>, String> {
        match self {
            Self::Postgres(store) => store.list_backups().await,
        }
    }

    async fn insert_backup(&self, backup: &Backup) -> Result<(), String> {
        match self {
            Self::Postgres(store) => store.insert_backup(backup).await,
        }
    }

    async fn get_backup_file_path(&self, id: &str) -> Result<String, String> {
        match self {
            Self::Postgres(store) => store.get_backup_file_path(id).await,
        }
    }

    async fn delete_backup(&self, id: &str) -> Result<u64, String> {
        match self {
            Self::Postgres(store) => store.delete_backup(id).await,
        }
    }
}

/// libpq `key=value` connection strings (the installer writes
/// `host=/var/run/postgresql dbname=screentra_cast user=board`).
fn postgres_tool_environment_from_key_value(
    connection: &str,
) -> Result<Vec<(String, String)>, String> {
    let config = connection
        .parse::<tokio_postgres::Config>()
        .map_err(|_| "Invalid PostgreSQL connection string".to_string())?;
    let host = match config.get_hosts().first() {
        Some(tokio_postgres::config::Host::Tcp(name)) if !name.is_empty() => name.clone(),
        #[cfg(unix)]
        Some(tokio_postgres::config::Host::Unix(path)) => path.to_string_lossy().into_owned(),
        _ => return Err("PostgreSQL connection string must include a host".to_string()),
    };
    let database = config
        .get_dbname()
        .filter(|database| !database.is_empty())
        .ok_or_else(|| "PostgreSQL connection string must include a database name".to_string())?;
    let mut environment = vec![
        ("PGHOST".to_string(), host),
        (
            "PGPORT".to_string(),
            config
                .get_ports()
                .first()
                .copied()
                .unwrap_or(5432)
                .to_string(),
        ),
        ("PGDATABASE".to_string(), database.to_string()),
    ];
    if let Some(user) = config.get_user().filter(|user| !user.is_empty()) {
        environment.push(("PGUSER".to_string(), user.to_string()));
    }
    if let Some(password) = config.get_password() {
        let password = String::from_utf8(password.to_vec())
            .map_err(|_| "PostgreSQL password is not valid UTF-8".to_string())?;
        environment.push(("PGPASSWORD".to_string(), password));
    }
    Ok(environment)
}

pub(crate) fn postgres_tool_environment_from_url(
    database_url: &str,
) -> Result<Vec<(String, String)>, String> {
    // TLS settings (sslmode, sslrootcert, sslcert, sslkey; connection string or server.env) go to pg_dump/psql as
    // PGSSLMODE/PGSSLROOTCERT/PGSSLCERT/PGSSLKEY so backups and restores use the same protection as the server.
    let (stripped, tls) = crate::db_tls::split_connection_string(database_url)?;
    let mut environment = postgres_tool_environment_without_tls(&stripped)?;
    environment.extend(tls.tool_environment());
    Ok(environment)
}

fn postgres_tool_environment_without_tls(
    database_url: &str,
) -> Result<Vec<(String, String)>, String> {
    let trimmed = database_url.trim();
    if !trimmed.contains("://") && trimmed.contains('=') {
        return postgres_tool_environment_from_key_value(trimmed);
    }
    let parsed =
        url::Url::parse(database_url).map_err(|_| "Invalid PostgreSQL database URL".to_string())?;
    if parsed.scheme() != "postgres" && parsed.scheme() != "postgresql" {
        return Err("PostgreSQL database URL is required".to_string());
    }
    let host = parsed
        .host_str()
        .filter(|host| !host.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            parsed
                .query_pairs()
                .find(|(key, value)| key == "host" && !value.is_empty())
                .map(|(_, value)| value.into_owned())
        })
        .ok_or_else(|| "PostgreSQL database URL must include a host".to_string())?;
    let database = parsed
        .path()
        .trim_start_matches('/')
        .split('/')
        .next()
        .filter(|database| !database.is_empty())
        .ok_or_else(|| "PostgreSQL database URL must include a database name".to_string())?;
    let decode = |value: &str| {
        urlencoding::decode(value)
            .map(|decoded| decoded.into_owned())
            .map_err(|_| "Invalid percent-encoding in PostgreSQL database URL".to_string())
    };
    let mut environment = vec![
        ("PGHOST".to_string(), host.to_string()),
        (
            "PGPORT".to_string(),
            parsed.port().unwrap_or(5432).to_string(),
        ),
        ("PGDATABASE".to_string(), decode(database)?),
    ];
    if !parsed.username().is_empty() {
        environment.push(("PGUSER".to_string(), decode(parsed.username())?));
    }
    if let Some(password) = parsed.password() {
        environment.push(("PGPASSWORD".to_string(), decode(password)?));
    }
    Ok(environment)
}

fn validate_postgres_dump_file(path: &StdPath) -> Result<(), String> {
    let file = fs::File::open(path).map_err(|_| "Failed to read PostgreSQL dump".to_string())?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut has_dump_header = false;
    loop {
        line.clear();
        let bytes = reader
            .read_line(&mut line)
            .map_err(|_| "Failed to read PostgreSQL dump".to_string())?;
        if bytes == 0 {
            break;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("-- PostgreSQL database dump") {
            has_dump_header = true;
        }
        let upper = trimmed.to_ascii_uppercase();
        if trimmed.starts_with("\\connect")
            || trimmed.starts_with("\\!")
            || trimmed.starts_with("\\copy")
            || trimmed.starts_with("CREATE DATABASE")
            || (upper.starts_with("COPY ") && upper.contains(" PROGRAM "))
        {
            return Err("PostgreSQL dump contains an unsafe database or shell command".to_string());
        }
    }
    if !has_dump_header {
        return Err("PostgreSQL dump header is missing".to_string());
    }
    Ok(())
}

const BACKUP_COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

async fn run_bounded_status(
    mut command: Command,
    timeout: std::time::Duration,
) -> Result<std::process::ExitStatus, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to start command: {error}"))?;
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => Ok(status),
        Ok(Err(error)) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(format!("wait command: {error}"))
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err("command exceeded its timeout".to_string())
        }
    }
}

async fn create_postgres_dump(output_path: &StdPath) -> Result<(), String> {
    let database_url = crate::postgres::configured_database_url()?;
    let environment = postgres_tool_environment_from_url(&database_url)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(output_path)
            .map_err(|_| "Failed to prepare PostgreSQL dump file".to_string())?;
    }
    let mut command = Command::new("pg_dump");
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args([
            "--format=plain",
            "--clean",
            "--if-exists",
            "--no-owner",
            "--no-password",
            "--file",
        ])
        .arg(output_path)
        .envs(environment);
    let status = run_bounded_status(command, BACKUP_COMMAND_TIMEOUT).await?;
    if !status.success() {
        let _ = fs::remove_file(output_path);
        return Err("PostgreSQL dump failed".to_string());
    }
    let dump_size = fs::metadata(output_path)
        .map_err(|_| "PostgreSQL dump did not produce a file".to_string())?
        .len();
    if dump_size == 0 {
        let _ = fs::remove_file(output_path);
        return Err("PostgreSQL dump was empty".to_string());
    }
    if let Err(error) = validate_postgres_dump_file(output_path) {
        let _ = fs::remove_file(output_path);
        return Err(error);
    }
    Ok(())
}

async fn restore_postgres_dump(input_path: &StdPath) -> Result<(), String> {
    validate_postgres_dump_file(input_path)?;
    let database_url = crate::postgres::configured_database_url()?;
    let environment = postgres_tool_environment_from_url(&database_url)?;
    let mut command = Command::new("psql");
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args([
            "--no-password",
            "--no-psqlrc",
            "--set",
            "ON_ERROR_STOP=1",
            "--single-transaction",
            "--file",
        ])
        .arg(input_path)
        .envs(environment);
    let status = run_bounded_status(command, BACKUP_COMMAND_TIMEOUT).await?;
    if !status.success() {
        return Err("PostgreSQL restore failed".to_string());
    }
    Ok(())
}

pub async fn list_backups(
    State(db): State<AppState>,
) -> Result<AxumJson<Vec<Backup>>, (StatusCode, String)> {
    db.list_backups().await.map(AxumJson).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })
}

struct BackupQuiesceGuard;

impl BackupQuiesceGuard {
    async fn enter() -> Result<Self, String> {
        crate::maintenance::begin_backup_quiesce()?;
        // Give in-flight writers and background loops a moment to observe the pause.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        crate::maintenance::refresh_backup_quiesce_from_disk();
        Ok(Self)
    }
}

impl Drop for BackupQuiesceGuard {
    fn drop(&mut self) {
        crate::maintenance::end_backup_quiesce();
    }
}

fn backup_store(db: &AppState) -> std::sync::Arc<crate::postgres::PostgresStore> {
    match db {
        BackupMetadataRepository::Postgres(store) => store.clone(),
    }
}

async fn wait_for_running_server_quiesce() -> Result<(), String> {
    if !server_seems_running().await {
        return Ok(());
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        crate::maintenance::refresh_backup_quiesce_from_disk();
        if crate::maintenance::backup_ack_present() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err("the running server did not pause writes for a consistent backup".to_string())
}

async fn server_seems_running() -> bool {
    let addr = std::env::var("SIGNAGE_LISTEN_ADDR").unwrap_or_else(|_| "[::]:3000".to_string());
    tokio::time::timeout(
        std::time::Duration::from_millis(200),
        tokio::net::TcpStream::connect(&addr),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .is_some()
}

fn refuse_unmigrated_legacy_media(install_dir: &StdPath) -> Result<(), String> {
    if crate::backup_manifest::legacy_media_files_present(install_dir)? {
        return Err(
            "unmigrated legacy media is still present under ./uploads or ./trash; run screentra-cast --migrate-media-root before taking a backup"
                .to_string(),
        );
    }
    Ok(())
}

/// Create a consistent backup archive in `backup_dir`. Used by HTTP and CLI.
pub(crate) async fn create_backup_archive(
    store: &crate::postgres::PostgresStore,
    backup_dir: &StdPath,
    wait_for_remote_ack: bool,
) -> Result<Backup, String> {
    refuse_unmigrated_legacy_media(
        &std::env::current_dir().map_err(|error| format!("resolve working directory: {error}"))?,
    )?;
    let _quiesce = BackupQuiesceGuard::enter().await?;
    if wait_for_remote_ack {
        wait_for_running_server_quiesce().await?;
    }
    crate::heartbeat_buffer::flush_before_backup(store).await?;

    let id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let safe_ts = now.replace(':', "-");
    let name = format!("Backup {}", &now[..16]);
    let encryption_key = crate::backup_crypto::configured_key()
        .map_err(|error| format!("backup encryption key unusable: {error}"))?;

    let data_dir = signage_data_dir();
    let app_root =
        std::env::current_dir().map_err(|error| format!("resolve working directory: {error}"))?;
    fs::create_dir_all(backup_dir).map_err(|error| format!("create backup directory: {error}"))?;

    let filename = format!("ripley-signage-{}-{}.tar.gz", safe_ts, id);
    let full_path = format!("{}/{}", backup_dir.display(), filename);

    // Archive the installed app plus the runtime data directory. We cd to the
    // PARENT of each root and pass `./<basename>` so the basename appears in
    // archive paths. This lets us use `--exclude` and `--transform` reliably.
    let install_basename = StdPath::new(&app_root)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "install".to_string());
    let install_parent = StdPath::new(&app_root)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string());
    let data_basename = StdPath::new(&data_dir)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "data".to_string());
    let data_parent = StdPath::new(&data_dir)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string());
    let postgres_dump_path = {
        let parent = StdPath::new(&data_dir)
            .parent()
            .ok_or_else(|| "data directory has no parent for the PostgreSQL dump".to_string())?;
        let path = parent.join(format!(".screentra-postgres-dump-{id}.sql"));
        create_postgres_dump(&path).await?;
        Some(path)
    };
    let manifest =
        crate::backup_manifest::build_manifest(store, &app_root, StdPath::new(&data_dir), &now)
            .await?;
    let manifest_path = {
        let parent = StdPath::new(&data_dir)
            .parent()
            .ok_or_else(|| "data directory has no parent for the backup manifest".to_string())?;
        let path = parent.join(format!(".screentra-backup-manifest-{id}.json"));
        crate::backup_manifest::write_manifest_file(&path, &manifest)?;
        path
    };

    // Exclude pre-transform paths: `./<install_basename>/target` etc.
    // tar's --exclude matches before --transform runs.
    let mut cmd = Command::new("tar");
    cmd.arg("-czf")
        .arg(&full_path)
        // Store hard-linked files as regular files. Restore (safe_archive) rejects link entries, and install trees
        // with hard-linked copies (rollback snapshots made with `cp -al`) otherwise produce backups that cannot be
        // restored.
        .arg("--hard-dereference")
        .arg(format!("--exclude=./{}/target", install_basename))
        .arg(format!("--exclude=./{}/.git", install_basename))
        .arg(format!("--exclude=./{}/server-run.log", install_basename))
        .arg(format!("--exclude=./{}/server-run.pid", install_basename))
        .arg(format!("--exclude=./{}/backups", install_basename))
        // screentra-cast-signage-ca.crt inside the install dir is a published
        // copy of the local CA; only the protected certs copy is authoritative.
        .arg(format!(
            "--exclude=./{}/screentra-cast-signage-ca.crt",
            install_basename
        ))
        // Exclude old backups under data/ so each backup doesn't pack the
        // previous tarballs (~750 MB each, would explode size).
        .arg(format!("--exclude=./{}/backups", data_basename))
        // The PostgreSQL-native dump is added separately below.
        .arg(format!("--exclude=./{}/postgresql.sql", data_basename))
        // A restored data dir may still hold the previous archive's manifest; the fresh one is added below.
        .arg(format!(
            "--exclude=./{}/backup-manifest.json",
            data_basename
        ))
        // Transform: `./<install_basename>` -> `./app`, `./<data_basename>` -> `./data`.
        // Without the parent-cd trick above, the basenames don't appear in
        // archive paths and the transforms silently no-op.
        .arg("--transform")
        .arg(format!("s|./{}/|./app/|", install_basename))
        .arg("--transform")
        .arg(format!("s|./{}/|./data/|", data_basename))
        .arg("-C")
        .arg(&install_parent)
        .arg(format!("./{}", install_basename))
        .arg("-C")
        .arg(&data_parent)
        .arg(format!("./{}", data_basename));
    if let Some(path) = &postgres_dump_path {
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "PostgreSQL dump path is not valid UTF-8".to_string())?;
        cmd.arg("--transform")
            .arg(format!("s|./{filename}|./data/postgresql.sql|"))
            .arg("-C")
            .arg(path.parent().unwrap_or_else(|| StdPath::new(".")))
            .arg(format!("./{filename}"));
    }
    let manifest_filename = manifest_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "backup manifest path is not valid UTF-8".to_string())?;
    cmd.arg("--transform")
        .arg(format!(
            "s|./{manifest_filename}|./data/backup-manifest.json|"
        ))
        .arg("-C")
        .arg(manifest_path.parent().unwrap_or_else(|| StdPath::new(".")))
        .arg(format!("./{manifest_filename}"));

    let status = run_bounded_status(cmd, BACKUP_COMMAND_TIMEOUT).await;
    if let Some(path) = &postgres_dump_path {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_file(&manifest_path);
    let status = status?;

    if !status.success() {
        log::error!("backup tar creation failed");
        let _ = fs::remove_file(&full_path);
        return Err("backup archive creation failed".to_string());
    }

    if let Err(error) = restrict_backup_file(StdPath::new(&full_path)) {
        log::error!("restrict created backup permissions failed: {error}");
        let _ = fs::remove_file(&full_path);
        return Err(error);
    }

    let full_path = match encryption_key {
        None => full_path,
        Some(key) => {
            let encrypted_path = format!("{full_path}{}", crate::backup_crypto::ENCRYPTED_SUFFIX);
            let (src, dst) = (PathBuf::from(&full_path), PathBuf::from(&encrypted_path));
            let result = tokio::task::spawn_blocking(move || {
                crate::backup_crypto::encrypt_file(&key, &src, &dst)
            })
            .await;
            let _ = fs::remove_file(&full_path);
            if !matches!(result, Ok(Ok(()))) {
                log::error!("backup encryption failed: {result:?}");
                let _ = fs::remove_file(&encrypted_path);
                return Err("Backup encryption failed".to_string());
            }
            if let Err(error) = restrict_backup_file(StdPath::new(&encrypted_path)) {
                log::error!("restrict encrypted backup permissions failed: {error}");
                let _ = fs::remove_file(&encrypted_path);
                return Err(error);
            }
            encrypted_path
        }
    };

    let size = match fs::metadata(&full_path) {
        Ok(metadata) => metadata.len(),
        Err(error) => {
            log::error!("inspect created backup failed: {error}");
            let _ = fs::remove_file(&full_path);
            return Err(format!("inspect created backup: {error}"));
        }
    };

    crate::backup_manifest::write_backup_sidecar_metadata(
        &full_path,
        &manifest.consistency_mode,
        manifest.consistent_read_only,
    )?;

    Ok(Backup {
        id,
        name,
        created_at: now,
        file_path: full_path,
        size_bytes: size,
        consistency_mode: Some(manifest.consistency_mode),
        consistent_read_only: Some(manifest.consistent_read_only),
    })
}

pub async fn create_backup(
    State(db): State<AppState>,
) -> Result<AxumJson<Backup>, (StatusCode, String)> {
    let backup_dir = checked_backup_dir(true).map_err(|error| {
        log::error!("backup directory unavailable: {error}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    let store = backup_store(&db);
    let backup = create_backup_archive(&store, &backup_dir, false)
        .await
        .map_err(|error| {
            log::error!("create backup failed: {error}");
            if error.contains("encryption key") {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "The backup encryption key is not usable; see the server log".to_string(),
                )
            } else if error.contains("unmigrated legacy media") {
                (StatusCode::CONFLICT, error)
            } else if error == "Backup encryption failed" {
                (StatusCode::INTERNAL_SERVER_ERROR, error)
            } else {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error".to_string(),
                )
            }
        })?;
    if let Err(error) = db.insert_backup(&backup).await {
        let _ = fs::remove_file(&backup.file_path);
        let _ = fs::remove_file(crate::backup_manifest::sidecar_path(&backup.file_path));
        log::error!("register created backup failed: {error}");
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        ));
    }
    Ok(AxumJson(backup))
}

const SOFTWARE_BACKUP_SETTINGS_FILE: &str = "server-software-backup-settings.json";
const MAX_SOFTWARE_BACKUP_BYTES: u64 = 1 << 30;

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoftwareBackupDestination {
    Local,
    Remote,
    Both,
}

impl Default for SoftwareBackupDestination {
    fn default() -> Self {
        Self::Remote
    }
}

impl SoftwareBackupDestination {
    fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
            Self::Both => "both",
        }
    }

    fn needs_local(self) -> bool {
        matches!(self, Self::Local | Self::Both)
    }

    fn needs_remote(self) -> bool {
        matches!(self, Self::Remote | Self::Both)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SoftwareBackupDestinationResult {
    pub filename: Option<String>,
    pub success: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct SoftwareBackupRecord {
    filename: String,
    bytes: u64,
    sha256: String,
    version: String,
    git_commit: String,
    created_at: String,
    #[serde(default)]
    local: Option<SoftwareBackupDestinationResult>,
    #[serde(default)]
    remote: Option<SoftwareBackupDestinationResult>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
struct SoftwareBackupShareConfig {
    kind: Option<String>,
    server: Option<String>,
    remote_path: Option<String>,
    label: Option<String>,
    managed: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
struct SoftwareBackupSettings {
    // This is always the local mount path used by the backup writer. It is
    // never a remote URL and never contains credentials.
    share_path: Option<String>,
    #[serde(default)]
    share: SoftwareBackupShareConfig,
    #[serde(default)]
    destination: SoftwareBackupDestination,
    last_backup: Option<SoftwareBackupRecord>,
}

#[derive(serde::Deserialize)]
pub struct SoftwareBackupShareRequest {
    // Legacy requests may still provide an already-mounted local path.
    pub share_path: Option<String>,
    // Managed requests provide these fields; username/password are accepted
    // only for this request and are never placed in settings or responses.
    pub kind: Option<String>,
    pub server: Option<String>,
    pub remote_path: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub domain: Option<String>,
    pub label: Option<String>,
}

#[derive(serde::Deserialize)]
pub struct SoftwareBackupDestinationRequest {
    pub destination: SoftwareBackupDestination,
}

#[derive(Debug, serde::Serialize)]
pub struct SoftwareBackupSettingsResponse {
    pub configured: bool,
    pub share_path: Option<String>,
    pub share_kind: Option<String>,
    pub share_server: Option<String>,
    pub share_remote_path: Option<String>,
    pub share_label: Option<String>,
    pub managed_share: bool,
    pub mounted: bool,
    pub destination: &'static str,
    pub available: bool,
    pub writable: bool,
    pub local_available: bool,
    pub local_writable: bool,
    pub last_backup: Option<SoftwareBackupRecord>,
}

fn software_backup_settings_path() -> PathBuf {
    PathBuf::from(signage_data_dir()).join(SOFTWARE_BACKUP_SETTINGS_FILE)
}

fn load_software_backup_settings() -> Result<SoftwareBackupSettings, String> {
    let path = software_backup_settings_path();
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| format!("parse software backup settings: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(error) => Err(format!("read software backup settings: {error}")),
    }
}

fn save_software_backup_settings(settings: &SoftwareBackupSettings) -> Result<(), String> {
    let path = software_backup_settings_path();
    let parent = path
        .parent()
        .ok_or_else(|| "software backup settings has no parent".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("create backup settings directory: {error}"))?;
    let temporary = parent.join(format!(
        ".{}.tmp-{}",
        SOFTWARE_BACKUP_SETTINGS_FILE,
        Uuid::new_v4()
    ));
    let bytes = serde_json::to_vec_pretty(settings)
        .map_err(|error| format!("serialize software backup settings: {error}"))?;
    fs::write(&temporary, bytes)
        .map_err(|error| format!("write software backup settings: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(&temporary)
            .map_err(|error| format!("inspect software backup settings: {error}"))?
            .permissions();
        permissions.set_mode(0o600);
        fs::set_permissions(&temporary, permissions)
            .map_err(|error| format!("restrict software backup settings: {error}"))?;
    }
    if let Err(error) = fs::rename(&temporary, &path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("replace software backup settings: {error}"));
    }
    Ok(())
}

fn validate_software_backup_share(raw: &str, test_write: bool) -> Result<PathBuf, String> {
    let value = raw.trim();
    if value.is_empty() || value.len() > 4096 || value.contains('\0') {
        return Err("Shared backup folder path is invalid".to_string());
    }
    let path = PathBuf::from(value);
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err("Shared backup folder must be an absolute path without '..'".to_string());
    }
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| format!("Shared backup folder is unavailable: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(
            "Shared backup folder must be an existing directory, not a symlink".to_string(),
        );
    }
    if test_write {
        let probe = path.join(format!(
            ".screentra-cast-backup-write-test-{}",
            Uuid::new_v4()
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .map_err(|error| format!("Shared backup folder is not writable: {error}"))?;
        file.write_all(b"screentra-cast backup write test")
            .map_err(|error| format!("Shared backup folder write test failed: {error}"))?;
        file.sync_all()
            .map_err(|error| format!("Shared backup folder sync test failed: {error}"))?;
        drop(file);
        fs::remove_file(&probe)
            .map_err(|error| format!("Shared backup folder cleanup failed: {error}"))?;
    }
    Ok(path)
}

fn local_software_backup_dir(test_write: bool) -> Result<PathBuf, String> {
    let data_dir = PathBuf::from(signage_data_dir());
    checked_backup_dir(true)?;
    let path = data_dir.join("software-backups");
    fs::create_dir_all(&path)
        .map_err(|error| format!("create local software backup folder: {error}"))?;
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| format!("inspect local software backup folder: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("Local software backup folder is invalid".to_string());
    }
    if test_write {
        validate_software_backup_share(&path.to_string_lossy(), true)?;
    }
    Ok(path)
}

fn copy_software_backup_to_destination(
    source: &StdPath,
    destination: &StdPath,
    filename: &str,
    expected_sha256: &str,
) -> Result<(), String> {
    let destination = validate_software_backup_share(&destination.to_string_lossy(), false)?;
    let final_path = destination.join(filename);
    if final_path.exists() {
        return Err("backup filename already exists".to_string());
    }
    let temporary = destination.join(format!(".{}.tmp-{}", filename, Uuid::new_v4()));
    let result = (|| {
        fs::copy(source, &temporary)
            .map_err(|_| "copy backup to destination failed".to_string())?;
        restrict_backup_file(&temporary)?;
        let copied_sha256 = crate::version::sha256_of_file(&temporary)?;
        if copied_sha256 != expected_sha256 {
            return Err("backup digest verification failed".to_string());
        }
        fs::rename(&temporary, &final_path)
            .map_err(|_| "finalize backup at destination failed".to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

const SOFTWARE_BACKUP_SHARE_HELPER: &str = "/usr/local/libexec/screentra-cast-share-helper";
const SOFTWARE_BACKUP_MANAGED_MOUNT_PATH: &str = "/mnt/screentra-cast-backups/software";

#[derive(serde::Serialize)]
struct ShareHelperRequest<'a> {
    operation: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    server: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    password: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    domain: Option<&'a str>,
}

#[derive(serde::Deserialize)]
struct ShareHelperResponse {
    ok: bool,
    mounted: bool,
    mount_path: Option<String>,
    error: Option<String>,
}

/// Root-owned socket in front of the share helper (systemd `screentra-cast-share-helper.socket`,
/// one helper instance per connection). The server unit runs with NoNewPrivileges, which makes
/// `sudo` impossible, so the socket is the supported path; `sudo -n` is only a fallback for
/// development installs without the socket.
const SOFTWARE_BACKUP_SHARE_HELPER_SOCKET: &str = "/run/screentra-cast-share-helper.sock";
const SHARE_HELPER_MAX_RESPONSE: usize = 64 * 1024;

fn share_helper_socket_path() -> PathBuf {
    std::env::var("SIGNAGE_SHARE_HELPER_SOCKET")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(SOFTWARE_BACKUP_SHARE_HELPER_SOCKET))
}

async fn share_helper_exchange_socket(
    socket: &StdPath,
    payload: &[u8],
) -> Result<(bool, Vec<u8>), String> {
    let exchange = async {
        let mut stream = tokio::net::UnixStream::connect(socket)
            .await
            .map_err(|_| "server share helper is not available".to_string())?;
        stream
            .write_all(payload)
            .await
            .map_err(|_| "server share helper request failed".to_string())?;
        stream
            .shutdown()
            .await
            .map_err(|_| "server share helper request failed".to_string())?;
        let mut output = Vec::new();
        (&mut stream)
            .take(SHARE_HELPER_MAX_RESPONSE as u64 + 1)
            .read_to_end(&mut output)
            .await
            .map_err(|_| "server share helper failed".to_string())?;
        Ok::<_, String>((true, output))
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), exchange)
        .await
        .map_err(|_| "server share helper timed out".to_string())?
}

async fn share_helper_exchange_sudo(payload: &[u8]) -> Result<(bool, Vec<u8>), String> {
    let mut child = Command::new("sudo")
        .args(["-n", SOFTWARE_BACKUP_SHARE_HELPER])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "server share helper is not available".to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(payload)
            .await
            .map_err(|_| "server share helper request failed".to_string())?;
    }
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| "server share helper timed out".to_string())?
    .map_err(|_| "server share helper failed".to_string())?;
    Ok((output.status.success(), output.stdout))
}

fn parse_share_helper_output(success: bool, stdout: &[u8]) -> Result<ShareHelperResponse, String> {
    if stdout.len() > SHARE_HELPER_MAX_RESPONSE {
        return Err("server share helper returned an invalid response".to_string());
    }
    let response: ShareHelperResponse = serde_json::from_slice(stdout)
        .map_err(|_| "server share helper returned an invalid response".to_string())?;
    if !success || !response.ok {
        // The helper deliberately returns only a generic, credential-free
        // error. Do not relay command output or mount details to the UI.
        return Err(response
            .error
            .unwrap_or_else(|| "server share operation failed".to_string()));
    }
    Ok(response)
}

async fn run_share_helper(request: &ShareHelperRequest<'_>) -> Result<ShareHelperResponse, String> {
    let payload = serde_json::to_vec(request)
        .map_err(|_| "share request could not be prepared".to_string())?;
    let socket = share_helper_socket_path();
    let (success, stdout) = if socket.exists() {
        share_helper_exchange_socket(&socket, &payload).await?
    } else {
        share_helper_exchange_sudo(&payload).await?
    };
    parse_share_helper_output(success, &stdout)
}

fn path_is_mounted(path: &StdPath) -> bool {
    StdCommand::new("mountpoint")
        .args(["-q", &path.to_string_lossy()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn software_backup_settings_response(
    settings: SoftwareBackupSettings,
) -> SoftwareBackupSettingsResponse {
    let (available, writable) = match settings.share_path.as_deref() {
        Some(path) => {
            let mounted = if settings.share.managed {
                path_is_mounted(StdPath::new(path))
            } else {
                true
            };
            if !mounted {
                (false, false)
            } else {
                match validate_software_backup_share(path, true) {
                    Ok(_) => (true, true),
                    Err(_) => {
                        let available = fs::symlink_metadata(path)
                            .map(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
                            .unwrap_or(false);
                        (available, false)
                    }
                }
            }
        }
        None => (false, false),
    };
    let mounted = settings
        .share_path
        .as_deref()
        .map(|path| {
            if settings.share.managed {
                path_is_mounted(StdPath::new(path))
            } else {
                available
            }
        })
        .unwrap_or(false);
    let (local_available, local_writable) = match local_software_backup_dir(true) {
        Ok(path) => (
            true,
            validate_software_backup_share(&path.to_string_lossy(), true).is_ok(),
        ),
        Err(_) => (false, false),
    };
    SoftwareBackupSettingsResponse {
        configured: settings.share_path.is_some(),
        share_path: settings.share_path,
        share_kind: settings.share.kind,
        share_server: settings.share.server,
        share_remote_path: settings.share.remote_path,
        share_label: settings.share.label,
        managed_share: settings.share.managed,
        mounted,
        destination: settings.destination.as_str(),
        available,
        writable,
        local_available,
        local_writable,
        last_backup: settings.last_backup,
    }
}

pub async fn get_software_backup_settings(
) -> Result<AxumJson<SoftwareBackupSettingsResponse>, (StatusCode, String)> {
    let settings = load_software_backup_settings().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    Ok(AxumJson(software_backup_settings_response(settings)))
}

pub async fn save_software_backup_share(
    Json(request): Json<SoftwareBackupShareRequest>,
) -> Result<AxumJson<SoftwareBackupSettingsResponse>, (StatusCode, String)> {
    let managed = request.kind.is_some()
        || request.server.is_some()
        || request.remote_path.is_some()
        || request.username.is_some()
        || request.password.is_some()
        || request.domain.is_some();
    let mut settings = load_software_backup_settings().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;

    if managed {
        let kind = request
            .kind
            .as_deref()
            .ok_or((StatusCode::BAD_REQUEST, "Select SMB or NFS".to_string()))?;
        if kind != "smb" && kind != "nfs" {
            return Err((StatusCode::BAD_REQUEST, "Share type is invalid".to_string()));
        }
        let server = request.server.as_deref().ok_or((
            StatusCode::BAD_REQUEST,
            "Enter the share server".to_string(),
        ))?;
        let remote_path = request.remote_path.as_deref().ok_or((
            StatusCode::BAD_REQUEST,
            "Enter the SMB share or NFS export".to_string(),
        ))?;
        if server.trim().is_empty()
            || server.len() > 255
            || remote_path.trim().is_empty()
            || remote_path.len() > 1024
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "Share connection details are invalid".to_string(),
            ));
        }
        if kind == "smb"
            && (request.username.as_deref().unwrap_or("").is_empty()
                || request.password.as_deref().unwrap_or("").is_empty())
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "SMB username and password are required".to_string(),
            ));
        }
        let helper_request = ShareHelperRequest {
            operation: "configure",
            kind: Some(kind),
            server: Some(server),
            remote_path: Some(remote_path),
            username: request.username.as_deref(),
            password: request.password.as_deref(),
            domain: request.domain.as_deref(),
        };
        let helper_response = run_share_helper(&helper_request)
            .await
            .map_err(|error| (StatusCode::BAD_GATEWAY, error))?;
        if !helper_response.mounted {
            return Err((
                StatusCode::BAD_GATEWAY,
                "Server share did not become mounted".to_string(),
            ));
        }
        let mount_path = helper_response
            .mount_path
            .filter(|path| path == SOFTWARE_BACKUP_MANAGED_MOUNT_PATH)
            .ok_or((
                StatusCode::BAD_GATEWAY,
                "Server share helper returned an invalid mount path".to_string(),
            ))?;
        settings.share_path = Some(mount_path);
        settings.share = SoftwareBackupShareConfig {
            kind: Some(kind.to_string()),
            server: Some(server.to_string()),
            remote_path: Some(remote_path.to_string()),
            label: request
                .label
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            managed: true,
        };
    } else {
        let raw_path = request.share_path.as_deref().ok_or((
            StatusCode::BAD_REQUEST,
            "Enter a share or configure SMB/NFS details".to_string(),
        ))?;
        let path = validate_software_backup_share(raw_path, true)
            .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
        settings.share_path = Some(path.to_string_lossy().to_string());
        settings.share = SoftwareBackupShareConfig::default();
    }
    save_software_backup_settings(&settings).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    Ok(AxumJson(software_backup_settings_response(settings)))
}

pub async fn save_software_backup_destination(
    Json(request): Json<SoftwareBackupDestinationRequest>,
) -> Result<AxumJson<SoftwareBackupSettingsResponse>, (StatusCode, String)> {
    let mut settings = load_software_backup_settings().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    settings.destination = request.destination;
    save_software_backup_settings(&settings).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    Ok(AxumJson(software_backup_settings_response(settings)))
}

pub async fn clear_software_backup_share(
) -> Result<AxumJson<SoftwareBackupSettingsResponse>, (StatusCode, String)> {
    let mut settings = load_software_backup_settings().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    if settings.share.managed {
        let helper_request = ShareHelperRequest {
            operation: "remove",
            kind: None,
            server: None,
            remote_path: None,
            username: None,
            password: None,
            domain: None,
        };
        run_share_helper(&helper_request)
            .await
            .map_err(|error| (StatusCode::BAD_GATEWAY, error))?;
    }
    settings.share_path = None;
    settings.share = SoftwareBackupShareConfig::default();
    save_software_backup_settings(&settings).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    Ok(AxumJson(software_backup_settings_response(settings)))
}

pub async fn create_software_backup(
) -> Result<AxumJson<SoftwareBackupSettingsResponse>, (StatusCode, String)> {
    let mut settings = load_software_backup_settings().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    let destination = settings.destination;
    let local = if destination.needs_local() {
        Some(local_software_backup_dir(true).map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Local software backup folder is unavailable".to_string(),
            )
        })?)
    } else {
        None
    };
    let remote = if destination.needs_remote() {
        let configured_path = settings.share_path.clone().ok_or((
            StatusCode::BAD_REQUEST,
            "Configure and test a remote shared folder first".to_string(),
        ))?;
        Some(
            validate_software_backup_share(&configured_path, true)
                .map_err(|error| (StatusCode::BAD_REQUEST, error))?,
        )
    } else {
        None
    };

    let data_dir = PathBuf::from(signage_data_dir());
    checked_backup_dir(true).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Server software backup staging is unavailable".to_string(),
        )
    })?;
    let source = data_dir.join(format!(
        ".screentra-server-software-backup-{}.tar.gz",
        Uuid::new_v4()
    ));
    let manifest = match crate::version::export_update_bundle(&source) {
        Ok(manifest) => manifest,
        Err(error) => {
            let _ = fs::remove_file(&source);
            log::error!("server software backup export failed: {error}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Server software backup failed".to_string(),
            ));
        }
    };
    let size = fs::metadata(&source)
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Server software backup failed".to_string(),
            )
        })?
        .len();
    if size == 0 || size > MAX_SOFTWARE_BACKUP_BYTES {
        let _ = fs::remove_file(&source);
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "Server software backup is outside the permitted size limit".to_string(),
        ));
    }
    restrict_backup_file(&source).map_err(|_| {
        let _ = fs::remove_file(&source);
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Server software backup failed".to_string(),
        )
    })?;
    let sha256 = crate::version::sha256_of_file(&source).map_err(|_| {
        let _ = fs::remove_file(&source);
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Server software backup could not be verified".to_string(),
        )
    })?;
    let now = Utc::now();
    let filename = format!(
        "screentra-server-software-backup-{}-{}.tar.gz",
        now.format("%Y%m%dT%H%M%SZ"),
        &Uuid::new_v4().to_string()[..8]
    );
    let local_result = local.map(|path| {
        match copy_software_backup_to_destination(&source, &path, &filename, &sha256) {
            Ok(()) => SoftwareBackupDestinationResult {
                filename: Some(filename.clone()),
                success: true,
                error: None,
            },
            Err(_) => SoftwareBackupDestinationResult {
                filename: None,
                success: false,
                error: Some("local destination failed".to_string()),
            },
        }
    });
    let remote_result = remote.map(|path| {
        match copy_software_backup_to_destination(&source, &path, &filename, &sha256) {
            Ok(()) => SoftwareBackupDestinationResult {
                filename: Some(filename.clone()),
                success: true,
                error: None,
            },
            Err(_) => SoftwareBackupDestinationResult {
                filename: None,
                success: false,
                error: Some("remote destination failed".to_string()),
            },
        }
    });
    let local_ok = local_result
        .as_ref()
        .map(|result| result.success)
        .unwrap_or(false);
    let remote_ok = remote_result
        .as_ref()
        .map(|result| result.success)
        .unwrap_or(false);
    let any_success = local_ok || remote_ok;
    let all_success =
        (!destination.needs_local() || local_ok) && (!destination.needs_remote() || remote_ok);
    let record = SoftwareBackupRecord {
        filename,
        bytes: size,
        sha256,
        version: manifest.version,
        git_commit: manifest.git_commit,
        created_at: now.to_rfc3339(),
        local: local_result,
        remote: remote_result,
    };
    let _ = fs::remove_file(&source);
    settings.last_backup = Some(record);
    save_software_backup_settings(&settings).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Server software backup metadata could not be saved".to_string(),
        )
    })?;
    if !any_success {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Server software backup could not be stored".to_string(),
        ));
    }
    if !all_success {
        log::warn!("server software backup completed with a destination failure");
    }
    Ok(AxumJson(software_backup_settings_response(settings)))
}

fn restrict_backup_file(path: &StdPath) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = fs::symlink_metadata(path)
            .map_err(|error| format!("inspect backup permissions: {error}"))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err("backup path is not a regular file".to_string());
        }
        let mut permissions = metadata.permissions();
        permissions.set_mode(0o600);
        fs::set_permissions(path, permissions)
            .map_err(|error| format!("restrict backup permissions: {error}"))?;
    }
    Ok(())
}

fn signage_data_dir() -> String {
    if let Ok(dir) = std::env::var("SIGNAGE_DATA_DIR") {
        return dir;
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/home/ripley".to_string());
    format!("{}/.local/share/signage", home)
}

fn checked_backup_dir(create: bool) -> Result<PathBuf, String> {
    let data_dir = PathBuf::from(signage_data_dir());
    let mut current = data_dir.as_path();
    loop {
        match fs::symlink_metadata(current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err("Invalid backup data directory".to_string());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("inspect backup data directory: {error}")),
        }
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent;
    }
    match fs::symlink_metadata(&data_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err("Invalid backup data directory".to_string());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => {
            fs::create_dir_all(&data_dir)
                .map_err(|error| format!("create backup data directory: {error}"))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err("Backup data directory is unavailable".to_string());
        }
        Err(error) => return Err(format!("inspect backup data directory: {error}")),
    }
    let backup_dir = data_dir.join("backups");
    match fs::symlink_metadata(&backup_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err("Invalid backup storage directory".to_string())
        }
        Ok(_) => Ok(backup_dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => {
            fs::create_dir_all(&backup_dir)
                .map_err(|error| format!("create backup storage directory: {error}"))?;
            let metadata = fs::symlink_metadata(&backup_dir)
                .map_err(|error| format!("inspect backup storage directory: {error}"))?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err("Invalid backup storage directory".to_string());
            }
            Ok(backup_dir)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err("Backup storage directory is unavailable".to_string())
        }
        Err(error) => Err(format!("inspect backup storage directory: {error}")),
    }
}

const MAX_BACKUP_ID_BYTES: usize = 128;

fn validate_backup_id(id: &str) -> Result<(), (StatusCode, String)> {
    if id.is_empty()
        || id.len() > MAX_BACKUP_ID_BYTES
        || id.chars().any(|character| character.is_control())
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Invalid backup identifier".to_string(),
        ));
    }
    Ok(())
}

fn checked_backup_file(path: &str) -> Result<bool, String> {
    let backup_dir = checked_backup_dir(false)?;
    let candidate = StdPath::new(path);
    if candidate.parent() != Some(backup_dir.as_path()) {
        return Err("Backup file is outside the backup storage directory".to_string());
    }
    match fs::symlink_metadata(candidate) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err("Invalid backup file".to_string())
        }
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("inspect backup file: {error}")),
    }
}

#[derive(serde::Serialize)]
struct RestoreDryRunReport {
    install_dir: String,
    data_dir: String,
    service_name: String,
    service_kind: &'static str,
    backup_sha256: String,
    tarball_top_level_entries: Vec<String>,
    contains_core_database: bool,
    contains_postgresql_dump: bool,
    contains_trusted_service_staging: bool,
    would_extract_to_install: bool,
    would_extract_to_data: bool,
    would_restart_service: bool,
    contains_backup_manifest: bool,
    media_layout: Option<String>,
    consistency_mode: Option<String>,
    warnings: Vec<String>,
}

fn inspect_archive_manifest(
    archive_path: &str,
) -> Result<Option<crate::backup_manifest::BackupManifest>, String> {
    let contains = safe_archive::archive_contains_path(
        StdPath::new(archive_path),
        StdPath::new(crate::backup_manifest::MANIFEST_ARCHIVE_PATH),
    )?;
    if !contains {
        return Ok(None);
    }
    let extraction_root =
        std::env::temp_dir().join(format!("screentra-manifest-{}", Uuid::new_v4()));
    let result = (|| {
        safe_archive::extract_tar_gz(StdPath::new(archive_path), &extraction_root, 0)?;
        crate::backup_manifest::load_extracted_manifest(&extraction_root)
    })();
    let _ = fs::remove_dir_all(&extraction_root);
    result
}

fn validate_staged_restore(
    staging_root: &StdPath,
) -> Result<Option<crate::backup_manifest::BackupManifest>, String> {
    crate::backup_manifest::load_extracted_manifest(staging_root)
}

#[derive(serde::Serialize)]
struct RestoreResult {
    status: &'static str,
    install_dir: String,
    data_dir: String,
    service_name: String,
    service_kind: &'static str,
    sha256_pre: String,
    sha256_post: String,
    duration_ms: u64,
    pre_restore_dir: Option<String>,
    pre_restore_database_dump: Option<String>,
    restored_at: String,
}

/// For an encrypted backup (backup_crypto), decrypt it to a private temporary file in the backup directory and return
/// that path plus a guard that deletes it; plain archives are returned as they are.
async fn plaintext_archive(
    path: &str,
) -> Result<(String, Option<crate::backup_crypto::TempPlaintext>), (StatusCode, String)> {
    let encrypted = crate::backup_crypto::is_encrypted(StdPath::new(path)).map_err(|error| {
        log::warn!("backup inspection failed: {error}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    if !encrypted {
        return Ok((path.to_string(), None));
    }
    let key = match crate::backup_crypto::configured_key() {
        Ok(Some(key)) => key,
        Ok(None) => {
            return Err((
                StatusCode::BAD_REQUEST,
                format!(
                    "This backup is encrypted. Set {} to its key file to use it.",
                    crate::backup_crypto::KEY_FILE_ENV
                ),
            ))
        }
        Err(error) => {
            log::error!("backup encryption key unusable: {error}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "The backup encryption key is not usable; see the server log".to_string(),
            ));
        }
    };
    let dir = StdPath::new(path)
        .parent()
        .unwrap_or_else(|| StdPath::new("."))
        .to_path_buf();
    let tmp = dir.join(format!(".decrypted-{}.tar.gz", Uuid::new_v4()));
    let guard = crate::backup_crypto::TempPlaintext(tmp.clone());
    let src = PathBuf::from(path);
    let result =
        tokio::task::spawn_blocking(move || crate::backup_crypto::decrypt_file(&key, &src, &tmp))
            .await
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error".to_string(),
                )
            })?;
    if let Err(error) = result {
        log::warn!("backup decryption failed: {error}");
        return Err((
            StatusCode::BAD_REQUEST,
            format!("The encrypted backup could not be decrypted: {error}"),
        ));
    }
    Ok((guard.0.to_string_lossy().to_string(), Some(guard)))
}

fn tar_top_level_entries(tarball: &str) -> Result<Vec<String>, String> {
    safe_archive::inspect_tar_gz(StdPath::new(tarball))
}

fn validate_postgres_archive(path: &StdPath) -> Result<(), String> {
    let contains_dump =
        safe_archive::archive_contains_path(path, StdPath::new("data/postgresql.sql"))?;
    if !contains_dump {
        return Err("backup archive does not contain data/postgresql.sql".to_string());
    }
    let extraction_root =
        std::env::temp_dir().join(format!("screentra-pg-upload-{}", Uuid::new_v4()));
    let result = (|| {
        safe_archive::extract_tar_gz(path, &extraction_root, 0)?;
        validate_postgres_dump_file(&extraction_root.join("data/postgresql.sql"))
    })();
    let _ = fs::remove_dir_all(&extraction_root);
    result
}

fn cleanup_postgres_rollback_dump(path: Option<&StdPath>) {
    if let Some(path) = path {
        let _ = fs::remove_file(path);
    }
}

async fn sha256_file(path: &str) -> Result<String, String> {
    const MAX_HASH_COMMAND_OUTPUT_BYTES: usize = 4096;
    let mut child = Command::new("sha256sum")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("sha256sum: {}", e))?;
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err("sha256sum stdout unavailable".to_string());
        }
    };
    let mut bytes = Vec::new();
    let read_result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        stdout
            .take((MAX_HASH_COMMAND_OUTPUT_BYTES + 1) as u64)
            .read_to_end(&mut bytes),
    )
    .await;
    match read_result {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(format!("sha256sum output: {}", error));
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err("sha256sum output timed out".to_string());
        }
    }
    if bytes.len() > MAX_HASH_COMMAND_OUTPUT_BYTES {
        let _ = child.kill().await;
        let _ = child.wait().await;
        return Err("sha256sum output exceeds its bound".to_string());
    }
    let status = match child.wait().await {
        Ok(status) => status,
        Err(error) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(format!("sha256sum wait: {}", error));
        }
    };
    if !status.success() {
        return Err("sha256sum failed".to_string());
    }
    let s = String::from_utf8_lossy(&bytes);
    Ok(s.split_whitespace().next().unwrap_or("").to_string())
}

fn configured_service_target_allowed(service: &str, kind: &str) -> bool {
    matches!(
        (service, kind),
        ("screentra-cast-server.service", "system")
            | ("signage.service", "system")
            | ("screentra-cast-server.service", "user")
            | ("signage-server.service", "user")
    )
}

async fn systemctl_action(action: &str, service: &str, kind: &str) -> Result<(), String> {
    // Unit tests must never act on a real service: the test-only service-name
    // override is not honored when it is outside the allow-list, so on a box with
    // the real unit installed `sudo -n systemctl restart screentra-cast-server`
    // would otherwise restart the production service.  Same result as the
    // "systemctl failed" path the tests already expect.
    #[cfg(test)]
    {
        let _ = (action, service, kind);
        return Err("service action failed".to_string());
    }
    #[cfg(not(test))]
    systemctl_action_real(action, service, kind).await
}

#[cfg(not(test))]
async fn systemctl_action_real(action: &str, service: &str, kind: &str) -> Result<(), String> {
    if !configured_service_target_allowed(service, kind) {
        log::warn!("refusing systemctl action for unapproved service target: kind={kind}");
        return Err("service action denied".to_string());
    }
    if action == "restart" && kind != "user" {
        // The hardened unit cannot sudo; this exits for systemd to restart when it is the supervised main process.
        let service = service.to_string();
        let kind = kind.to_string();
        return tokio::task::spawn_blocking(move || {
            crate::version::restart_service(&service, &kind)
        })
        .await
        .map_err(|_| "service action failed".to_string())?
        .map_err(|error| {
            eprintln!("systemctl action failed: {error}");
            "service action failed".to_string()
        });
    }
    let mut cmd = if kind == "user" {
        let mut c = Command::new("systemctl");
        c.arg("--user");
        c.arg(action);
        c.arg(service);
        c
    } else {
        let mut c = Command::new("sudo");
        c.arg("-n"); // non-interactive — fail loud if password is needed
        c.arg("systemctl");
        c.arg(action);
        c.arg(service);
        c
    };
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    let status = run_bounded_status(cmd, std::time::Duration::from_secs(30)).await?;
    if !status.success() {
        eprintln!("systemctl action failed: action={action} service={service}");
        return Err("service action failed".to_string());
    }
    Ok(())
}

pub async fn restore_backup(
    State(db): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<axum::http::Response<axum::body::Body>, (StatusCode, String)> {
    validate_backup_id(&id)?;
    use axum::body::Body;
    use axum::http::{header, StatusCode as SC};
    let backup_file_path = db.get_backup_file_path(&id).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;

    match checked_backup_file(&backup_file_path) {
        Ok(true) => {}
        Ok(false) => return Err((StatusCode::NOT_FOUND, "Backup not found".to_string())),
        Err(error) => {
            log::warn!("backup path validation failed: {error}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            ));
        }
    }

    // Detect service + dirs (same helpers create_backup uses).
    let install_dir = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "/opt/digital-signage".to_string());
    let data_dir = signage_data_dir();
    let (service_name, service_kind) = configured_service();

    // Encrypted backups are inspected and extracted from a decrypted temporary copy that is deleted on return.
    let (archive_path, plaintext_guard) = plaintext_archive(&backup_file_path).await?;

    let top = match tar_top_level_entries(&archive_path) {
        Ok(top) => top,
        Err(error) => {
            log::warn!("backup archive inspection failed: {error}");
            return Err((
                StatusCode::BAD_REQUEST,
                "Invalid backup archive".to_string(),
            ));
        }
    };
    let sha = sha256_file(&backup_file_path).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;

    let contains_postgresql_dump = safe_archive::archive_contains_path(
        StdPath::new(&archive_path),
        StdPath::new("data/postgresql.sql"),
    )
    .map_err(|error| {
        log::warn!("backup archive inspection failed: {error}");
        (
            StatusCode::BAD_REQUEST,
            "Invalid backup archive".to_string(),
        )
    })?;
    let contains_trusted_service_staging = safe_archive::archive_contains_path_prefix(
        StdPath::new(&archive_path),
        StdPath::new("data/trusted-services"),
    )
    .map_err(|error| {
        log::warn!("backup archive inspection failed: {error}");
        (
            StatusCode::BAD_REQUEST,
            "Invalid backup archive".to_string(),
        )
    })?;

    let mut warnings: Vec<String> = Vec::new();
    let would_app = top.iter().any(|e| e == "app");
    let would_data = top.iter().any(|e| e == "data");
    if !would_app {
        warnings
            .push("tarball has no `app/` top-level — install dir will not be restored".to_string());
    }
    if !would_data {
        warnings
            .push("tarball has no `data/` top-level — data dir will not be restored".to_string());
    }
    if !contains_postgresql_dump {
        warnings.push(
            "tarball has no `data/postgresql.sql` — PostgreSQL data cannot be restored".to_string(),
        );
    }
    if !contains_trusted_service_staging {
        warnings.push(
            "tarball has no `data/trusted-services/` — staged trusted-service metadata will not be restored".to_string(),
        );
    }

    let manifest = match inspect_archive_manifest(&archive_path) {
        Ok(manifest) => manifest,
        Err(error) => {
            log::warn!("backup manifest rejected: {error}");
            return Err((StatusCode::BAD_REQUEST, error));
        }
    };
    if manifest.is_none() {
        warnings.push(
            "tarball has no `data/backup-manifest.json` — restoring as a legacy archive"
                .to_string(),
        );
    }

    let report = RestoreDryRunReport {
        install_dir: install_dir.clone(),
        data_dir: data_dir.clone(),
        service_name: service_name.clone(),
        service_kind,
        backup_sha256: sha.clone(),
        tarball_top_level_entries: top,
        // The core database is the PostgreSQL dump (older SQLite-era archives carried
        // data/signage.db instead and cannot be restored by this server).
        contains_core_database: contains_postgresql_dump,
        contains_postgresql_dump,
        contains_trusted_service_staging,
        would_extract_to_install: would_app,
        would_extract_to_data: would_data,
        would_restart_service: true,
        contains_backup_manifest: manifest.is_some(),
        media_layout: manifest.as_ref().map(|item| item.media_layout.clone()),
        consistency_mode: manifest.as_ref().map(|item| item.consistency_mode.clone()),
        warnings: warnings.clone(),
    };

    // Dry-run gate. Without `?confirm=true` OR with `?dry_run=true`,
    // return the report (200) without touching disk.
    let want_dry_run = params.get("dry_run").map(|v| v == "true").unwrap_or(false);
    let confirmed = params.get("confirm").map(|v| v == "true").unwrap_or(false);
    if !confirmed || want_dry_run {
        let body = serde_json::json!({
            "status": "dry_run",
            "report": report,
        });
        let resp = Response::builder()
            .status(SC::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error".to_string(),
                )
            })?;
        return Ok(resp);
    }

    // === actual restore ===
    let started = std::time::Instant::now();
    let restored_at = Utc::now().to_rfc3339();

    // Stage the tarball OUTSIDE the install/data dirs but on the install
    // directory's filesystem. The final directory swaps use rename(2), so
    // choosing /var/tmp or $TMPDIR could cause EXDEV on split filesystems.
    let ts = chrono::Utc::now().timestamp_millis();
    let staging_parent = StdPath::new(&install_dir)
        .parent()
        .map(|path| path.to_string_lossy().to_string())
        .filter(|path| !path.is_empty())
        .ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to determine staging parent".to_string(),
        ))?;
    let staging_root = format!(
        "{}/ripley-restore-{}-{}",
        staging_parent,
        std::process::id(),
        ts
    );
    if let Err(e) = fs::create_dir_all(&staging_root) {
        log::error!("create backup restore staging failed: {e}");
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        ));
    }

    let extract_result =
        safe_archive::extract_tar_gz(StdPath::new(&archive_path), StdPath::new(&staging_root), 0);
    // The decrypted copy lives under the data directory, which is swapped below; delete it now.
    drop(plaintext_guard);
    if let Err(error) = extract_result {
        log::warn!("backup restore archive rejected: {error}");
        let _ = fs::remove_dir_all(&staging_root);
        return Err((
            StatusCode::BAD_REQUEST,
            "Invalid backup archive".to_string(),
        ));
    }

    let postgres_dump_path = {
        let path = StdPath::new(&staging_root).join("data/postgresql.sql");
        if !path.is_file() {
            let _ = fs::remove_dir_all(&staging_root);
            return Err((
                StatusCode::BAD_REQUEST,
                "PostgreSQL backup is missing data/postgresql.sql".to_string(),
            ));
        }
        if let Err(error) = validate_postgres_dump_file(&path) {
            log::warn!("PostgreSQL backup dump rejected: {error}");
            let _ = fs::remove_dir_all(&staging_root);
            return Err((
                StatusCode::BAD_REQUEST,
                "Invalid PostgreSQL dump".to_string(),
            ));
        }
        Some(path)
    };
    if let Err(error) = validate_staged_restore(StdPath::new(&staging_root)) {
        log::warn!("backup restore manifest rejected: {error}");
        let _ = fs::remove_dir_all(&staging_root);
        return Err((StatusCode::BAD_REQUEST, error));
    }
    let postgres_rollback_path = {
        let path =
            StdPath::new(&staging_parent).join(format!("screentra-postgres-rollback-{ts}.sql"));
        if let Err(error) = create_postgres_dump(&path).await {
            log::error!("PostgreSQL rollback dump failed: {error}");
            let _ = fs::remove_dir_all(&staging_root);
            let _ = fs::remove_file(&path);
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "PostgreSQL rollback dump failed".to_string(),
            ));
        }
        Some(path)
    };

    // Move existing install/data aside so the swap is atomic.
    let pre_restore_app = format!("{}.pre-restore-{}", install_dir, ts);
    let pre_restore_data = format!("{}.pre-restore-{}", data_dir, ts);
    if let Err(e) = fs::rename(&install_dir, &pre_restore_app) {
        log::error!("backup restore install rename failed: {e}");
        cleanup_postgres_rollback_dump(postgres_rollback_path.as_deref());
        let _ = fs::remove_dir_all(&staging_root);
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        ));
    }
    if let Err(e) = fs::rename(&data_dir, &pre_restore_data) {
        log::error!("backup restore data rename failed: {e}");
        cleanup_postgres_rollback_dump(postgres_rollback_path.as_deref());
        // Roll back the install rename.
        let _ = fs::rename(&pre_restore_app, &install_dir);
        let _ = fs::remove_dir_all(&staging_root);
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        ));
    }

    if let Err(e) = fs::rename(format!("{}/app", staging_root), &install_dir) {
        log::error!("backup restore app placement failed: {e}");
        cleanup_postgres_rollback_dump(postgres_rollback_path.as_deref());
        // Rollback both renames + remove staging.
        let _ = fs::rename(&pre_restore_app, &install_dir);
        let _ = fs::rename(&pre_restore_data, &data_dir);
        let _ = fs::remove_dir_all(&staging_root);
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        ));
    }
    if let Err(e) = fs::rename(format!("{}/data", staging_root), &data_dir) {
        log::error!("backup restore data placement failed: {e}");
        cleanup_postgres_rollback_dump(postgres_rollback_path.as_deref());
        // Rollback app placement, install rename, data rename.
        let _ = fs::remove_dir_all(&install_dir);
        let _ = fs::rename(&pre_restore_app, &install_dir);
        let _ = fs::rename(&pre_restore_data, &data_dir);
        let _ = fs::remove_dir_all(&staging_root);
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        ));
    }

    if let Some(rollback_path) = postgres_rollback_path.as_ref() {
        if let Some(dump_path) = postgres_dump_path.as_ref() {
            let live_dump_path = StdPath::new(&data_dir).join(
                dump_path
                    .file_name()
                    .unwrap_or_else(|| std::ffi::OsStr::new("postgresql.sql")),
            );
            if let Err(error) = restore_postgres_dump(&live_dump_path).await {
                log::error!("PostgreSQL restore failed after filesystem swap: {error}");
                let _ = fs::remove_dir_all(&install_dir);
                let _ = fs::remove_dir_all(&data_dir);
                let _ = fs::rename(&pre_restore_app, &install_dir);
                let _ = fs::rename(&pre_restore_data, &data_dir);
                let rollback_error = restore_postgres_dump(rollback_path).await.err();
                let _ = fs::remove_file(rollback_path);
                let _ = fs::remove_dir_all(&staging_root);
                if rollback_error.is_some() {
                    log::error!("PostgreSQL rollback restore failed");
                }
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "PostgreSQL restore failed; filesystem rollback was attempted".to_string(),
                ));
            }
            if let Err(error) = fs::remove_file(&live_dump_path) {
                log::warn!("could not remove restored PostgreSQL dump: {error}");
            }
        }
    }

    // Older backups stored media under the install directory. Move those trees
    // into $SIGNAGE_DATA_DIR so this release can serve them. Startup retries if
    // this step fails; restore itself has already swapped the directories.
    match crate::media_migrate::migrate_install_media_into_data_dir(
        StdPath::new(&install_dir),
        StdPath::new(&data_dir),
    ) {
        Ok(report) if report.has_conflicts() => {
            warnings.push(format!(
                "media root migration after restore found conflicting files:\n{report}"
            ));
        }
        Ok(_) => {}
        Err(error) => {
            warnings.push(format!(
                "media root migration after restore failed: {error}"
            ));
        }
    }

    if let Some(rollback_path) = postgres_rollback_path.as_ref() {
        if let Err(error) = fs::remove_file(rollback_path) {
            warnings.push(format!(
                "could not remove PostgreSQL rollback dump: {error}"
            ));
        }
    }

    // Local backups live in data/backups, which backups exclude. Carry them over from the swapped-out data directory
    // so they (including the one just restored) stay listed and usable after the restore.
    let old_backups = StdPath::new(&pre_restore_data).join("backups");
    let new_backups = StdPath::new(&data_dir).join("backups");
    if old_backups.is_dir() && fs::symlink_metadata(&new_backups).is_err() {
        if let Err(error) = fs::rename(&old_backups, &new_backups) {
            warnings.push(format!(
                "could not carry local backups over to the restored data directory: {error}"
            ));
        }
    }

    let (consistency_mode, consistent_read_only) =
        crate::backup_manifest::read_backup_sidecar_metadata(&backup_file_path);
    let restored_backup = Backup {
        id: id.clone(),
        name: format!("Restored backup {}", &restored_at[..16]),
        created_at: restored_at.clone(),
        file_path: backup_file_path.clone(),
        size_bytes: fs::metadata(&backup_file_path)
            .map(|metadata| metadata.len())
            .unwrap_or_default(),
        consistency_mode,
        consistent_read_only,
    };
    if let Err(error) = db.insert_backup(&restored_backup).await {
        warnings.push(format!("backup metadata re-registration failed: {error}"));
    }

    crate::pg_notify::invalidate_all().await;

    // Staging dir should now be empty (we moved app/ and data/ out).
    let _ = fs::remove_dir_all(&staging_root);

    // Restart the service. Use --user or sudo -n; never hang on a TTY.
    // This is best-effort: a running binary under the dev box doesn't have
    // a systemd service, so systemctl will fail. We log the warning and
    // continue — the data on disk is already swapped.
    if let Err(e) = systemctl_action("restart", &service_name, service_kind).await {
        warnings.push(format!("service restart failed: {}", e));
    }

    // The data lives in PostgreSQL (restored from data/postgresql.sql), not in a file to hash.
    let post_sha = String::new();

    let result = RestoreResult {
        status: "restored",
        install_dir,
        data_dir,
        service_name,
        service_kind,
        sha256_pre: sha,
        sha256_post: post_sha,
        duration_ms: started.elapsed().as_millis() as u64,
        pre_restore_dir: Some(pre_restore_app),
        pre_restore_database_dump: None,
        restored_at,
    };

    let body = serde_json::json!({
        "status": "restored",
        "result": result,
        "warnings": warnings,
    });
    let resp = Response::builder()
        .status(SC::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?;
    Ok(resp)
}

pub async fn delete_backup(
    State(db): State<AppState>,
    Path(id): Path<String>,
) -> Result<axum::http::StatusCode, (StatusCode, String)> {
    validate_backup_id(&id)?;
    let file_path = db.get_backup_file_path(&id).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;

    match checked_backup_file(&file_path) {
        Ok(true) | Ok(false) => {}
        Err(error) => {
            log::warn!("backup path validation failed: {error}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            ));
        }
    }

    // Delete the file if it exists. Preserve the database record when the
    // filesystem refuses deletion so the operator can retry safely.
    if let Err(error) = fs::remove_file(&file_path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log::error!("delete backup file failed: {error}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            ));
        }
    }
    let _ = fs::remove_file(crate::backup_manifest::sidecar_path(&file_path));

    // Always delete the database record once the file is gone or already absent.
    db.delete_backup(&id).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub async fn upload_backup(
    State(db): State<AppState>,
    mut multipart: Multipart,
) -> Result<axum::http::StatusCode, (StatusCode, String)> {
    let backup_dir = checked_backup_dir(true).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;

    if let Ok(Some(field)) = multipart.next_field().await {
        let filename = field.file_name().unwrap_or("uploaded.tar.gz").to_string();
        // Strip any path separators from the filename.
        let safe_name = filename
            .rsplit('/')
            .next()
            .unwrap_or(&filename)
            .rsplit('\\')
            .next()
            .unwrap_or(&filename)
            .to_string();
        if safe_name.is_empty()
            || safe_name.contains("..")
            || safe_name
                .chars()
                .any(|character| character.is_ascii_control() || character == '"')
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "Invalid backup filename".to_string(),
            ));
        }
        let storage_name = format!("{}-{}", Uuid::new_v4(), safe_name);
        let full_path = format!("{}/{}", backup_dir.display(), storage_name);

        // Stream to a private temporary file rather than buffering an entire
        // multipart backup in memory. The limit is enforced while reading.
        let probe_path = format!("{}/.upload-{}", backup_dir.display(), Uuid::new_v4());
        let mut probe_file = tokio::fs::File::create(&probe_path).await.map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?;
        let mut size = 0_u64;
        let mut field = field;
        loop {
            let chunk = match field.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(error) => {
                    drop(probe_file);
                    let _ = tokio::fs::remove_file(&probe_path).await;
                    log::warn!("backup multipart read failed: {error}");
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "Invalid multipart upload".to_string(),
                    ));
                }
            };
            size = size.saturating_add(chunk.len() as u64);
            if size > MAX_BACKUP_UPLOAD_BYTES {
                drop(probe_file);
                let _ = tokio::fs::remove_file(&probe_path).await;
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Backup upload is too large".to_string(),
                ));
            }
            if let Err(error) = probe_file.write_all(&chunk).await {
                drop(probe_file);
                let _ = tokio::fs::remove_file(&probe_path).await;
                log::error!("write backup upload probe failed: {error}");
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error".to_string(),
                ));
            }
        }
        if let Err(error) = probe_file.flush().await {
            drop(probe_file);
            let _ = tokio::fs::remove_file(&probe_path).await;
            log::error!("flush backup upload probe failed: {error}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            ));
        }
        drop(probe_file);
        if let Err(error) = restrict_backup_file(StdPath::new(&probe_path)) {
            log::error!("restrict uploaded backup permissions failed: {error}");
            let _ = fs::remove_file(&probe_path);
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            ));
        }

        // An encrypted upload is checked through a decrypted temporary copy; the encrypted file is what gets kept.
        let (check_path, _plaintext_guard) = match plaintext_archive(&probe_path).await {
            Ok(v) => v,
            Err(error) => {
                let _ = fs::remove_file(&probe_path);
                return Err(error);
            }
        };

        // Verify it parses as a tarball with `app/` and/or `data/` at top
        // before saving. Reject anything else.
        let top = match tar_top_level_entries(&check_path) {
            Ok(t) => t,
            Err(error) => {
                let _ = fs::remove_file(&probe_path);
                log::warn!("uploaded backup is not a valid tarball: {error}");
                return Err((
                    StatusCode::BAD_REQUEST,
                    "Uploaded file is not a valid backup".to_string(),
                ));
            }
        };
        if !top.iter().any(|e| e == "app") && !top.iter().any(|e| e == "data") {
            let _ = fs::remove_file(&probe_path);
            return Err((
                StatusCode::BAD_REQUEST,
                "Uploaded backup has no app or data payload".to_string(),
            ));
        }

        validate_postgres_archive(StdPath::new(&check_path)).map_err(|error| {
            let _ = fs::remove_file(&probe_path);
            log::warn!("uploaded PostgreSQL backup failed validation: {error}");
            (
                StatusCode::BAD_REQUEST,
                "Uploaded PostgreSQL backup is missing or invalid".to_string(),
            )
        })?;

        if let Err(error) = fs::rename(&probe_path, &full_path) {
            let _ = fs::remove_file(&probe_path);
            log::error!("store uploaded backup failed: {error}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            ));
        }

        // Register in DB so the operator can pick this backup for restore
        // via PUT /api/backups/{id}?confirm=true. NO auto-restore.
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let size = size as i64;
        let name = format!("Uploaded {}", &now[..16]);
        let _backup = Backup {
            id: id.clone(),
            name: name.clone(),
            created_at: now.clone(),
            file_path: full_path.clone(),
            size_bytes: size as u64,
            consistency_mode: None,
            consistent_read_only: None,
        };
        if let Err(error) = db.insert_backup(&_backup).await {
            let _ = fs::remove_file(&full_path);
            log::error!("register uploaded backup failed: {error}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            ));
        }

        return Ok(axum::http::StatusCode::CREATED);
    }

    Err((StatusCode::BAD_REQUEST, "No file uploaded".to_string()))
}

pub async fn download_backup(
    Path(id): Path<String>,
    State(db): State<AppState>,
) -> Result<Response<axum::body::Body>, (StatusCode, String)> {
    validate_backup_id(&id)?;
    let file_path = db.get_backup_file_path(&id).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".to_string(),
        )
    })?;

    match checked_backup_file(&file_path) {
        Ok(true) => {}
        Ok(false) => return Err((StatusCode::NOT_FOUND, "Backup not found".to_string())),
        Err(error) => {
            log::warn!("backup path validation failed: {error}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            ));
        }
    }

    let path = StdPath::new(&file_path);
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or((StatusCode::NOT_FOUND, "Backup not found".to_string()))?;
    let header_filename: String = filename
        .chars()
        .map(|character| {
            if character.is_ascii_control() || character == '"' || character == '\\' {
                '_'
            } else {
                character
            }
        })
        .collect();
    let metadata =
        fs::metadata(path).map_err(|_| (StatusCode::NOT_FOUND, "Backup not found".to_string()))?;

    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "Backup not found".to_string()))?;
    let stream = tokio_util::io::ReaderStream::new(file);

    let body = axum::body::Body::from_stream(stream);

    let response = Response::builder()
        .header(
            "Content-Type",
            if header_filename.ends_with(crate::backup_crypto::ENCRYPTED_SUFFIX) {
                "application/octet-stream"
            } else {
                "application/gzip"
            },
        )
        .header(
            "Content-Disposition",
            format!("attachment; filename=\"{}\"", header_filename),
        )
        .header("Content-Length", metadata.len().to_string())
        .body(body)
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error".to_string(),
            )
        })?;
    Ok(response)
}

/// `screentra-cast --backup-create <dir>`
pub async fn run_cli_backup_create(destination: &StdPath) -> Result<String, String> {
    if destination.as_os_str().is_empty() {
        return Err("--backup-create requires an output directory".to_string());
    }
    match fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(format!(
                "backup destination is not a real directory: {}",
                destination.display()
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(destination)
                .map_err(|error| format!("create backup destination: {error}"))?;
        }
        Err(error) => return Err(format!("inspect backup destination: {error}")),
    }
    let store = crate::postgres::PostgresStore::connect().await?;
    let backup = create_backup_archive(&store, destination, true).await?;
    Ok(backup.file_path)
}

/// `screentra-cast --backup-restore <archive> [--dry-run]`
pub async fn run_cli_backup_restore(archive: &StdPath, dry_run: bool) -> Result<String, String> {
    let archive_path = archive
        .canonicalize()
        .map_err(|error| format!("open backup archive {}: {error}", archive.display()))?;
    let metadata = fs::symlink_metadata(&archive_path)
        .map_err(|error| format!("inspect backup archive: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err("backup archive is not a regular file".to_string());
    }
    if !dry_run && server_seems_running().await {
        return Err(
            "the Screentra Cast service is running; stop it before --backup-restore".to_string(),
        );
    }

    let archive_str = archive_path.to_string_lossy().to_string();
    let (plaintext, _guard) = plaintext_archive(&archive_str)
        .await
        .map_err(|(_, message)| message)?;
    let top = tar_top_level_entries(&plaintext)?;
    let contains_postgresql_dump = safe_archive::archive_contains_path(
        StdPath::new(&plaintext),
        StdPath::new("data/postgresql.sql"),
    )?;
    if !contains_postgresql_dump {
        return Err("backup archive does not contain data/postgresql.sql".to_string());
    }
    let manifest = inspect_archive_manifest(&plaintext)?;
    let install_dir =
        std::env::current_dir().map_err(|error| format!("resolve working directory: {error}"))?;
    let data_dir = signage_data_dir();
    let mut plan = String::new();
    plan.push_str("backup restore");
    if dry_run {
        plan.push_str(" (dry-run)\n");
    } else {
        plan.push('\n');
    }
    plan.push_str(&format!("archive: {}\n", archive_path.display()));
    plan.push_str(&format!("install dir: {}\n", install_dir.display()));
    plan.push_str(&format!("data dir: {data_dir}\n"));
    plan.push_str(&format!("top-level entries: {}\n", top.join(", ")));
    plan.push_str("contains data/postgresql.sql: yes\n");
    match &manifest {
        Some(manifest) => {
            plan.push_str("manifest: data/backup-manifest.json\n");
            plan.push_str(&format!("server_version: {}\n", manifest.server_version));
            plan.push_str(&format!(
                "schema_migrations: {}\n",
                manifest.schema_migrations.join(", ")
            ));
            plan.push_str(&format!("media_layout: {}\n", manifest.media_layout));
            plan.push_str(&format!(
                "hash_migration_state: {} ({}, {} objects)\n",
                manifest.hash_migration_state.status,
                if manifest.hash_migration_state.completed {
                    "completed"
                } else {
                    "not completed"
                },
                manifest.hash_migration_state.object_count
            ));
            plan.push_str(&format!(
                "consistency_mode: {} (consistent_read_only: {})\n",
                manifest.consistency_mode, manifest.consistent_read_only
            ));
            plan.push_str(&format!(
                "media_objects: {}\n",
                manifest.media_objects.len()
            ));
            if manifest.media_layout == crate::backup_manifest::MEDIA_LAYOUT_LEGACY_CWD {
                plan.push_str(
                    "legacy media layout: restore will move app/uploads and app/trash into the data dir\n",
                );
            }
        }
        None => {
            plan.push_str("manifest: none (legacy archive; restore stays backward-compatible)\n");
            plan.push_str(
                "legacy media: restore will move app/uploads and app/trash into the data dir if present\n",
            );
        }
    }
    if dry_run {
        plan.push_str("no files or database rows were changed\n");
        return Ok(plan);
    }

    restore_archive_cli(&plaintext, &install_dir, StdPath::new(&data_dir)).await?;
    plan.push_str("restore completed; start the service when ready\n");
    Ok(plan)
}

async fn restore_archive_cli(
    archive_path: &str,
    install_dir: &StdPath,
    data_dir: &StdPath,
) -> Result<(), String> {
    fs::create_dir_all(install_dir).map_err(|error| format!("create install dir: {error}"))?;
    fs::create_dir_all(data_dir).map_err(|error| format!("create data dir: {error}"))?;
    let ts = chrono::Utc::now().timestamp_millis();
    let staging_parent = install_dir
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| "failed to determine staging parent".to_string())?;
    let staging_root = staging_parent.join(format!("ripley-restore-{}-{}", std::process::id(), ts));
    fs::create_dir_all(&staging_root)
        .map_err(|error| format!("create restore staging: {error}"))?;
    if let Err(error) = safe_archive::extract_tar_gz(StdPath::new(archive_path), &staging_root, 0) {
        let _ = fs::remove_dir_all(&staging_root);
        return Err(format!("invalid backup archive: {error}"));
    }
    let dump_path = staging_root.join("data/postgresql.sql");
    if !dump_path.is_file() {
        let _ = fs::remove_dir_all(&staging_root);
        return Err("PostgreSQL backup is missing data/postgresql.sql".to_string());
    }
    if let Err(error) = validate_postgres_dump_file(&dump_path) {
        let _ = fs::remove_dir_all(&staging_root);
        return Err(error);
    }
    if let Err(error) = validate_staged_restore(&staging_root) {
        let _ = fs::remove_dir_all(&staging_root);
        return Err(error);
    }

    let rollback_path = staging_parent.join(format!("screentra-postgres-rollback-{ts}.sql"));
    let have_live_db = crate::postgres::configured_database_url().is_ok();
    if have_live_db {
        if let Err(error) = create_postgres_dump(&rollback_path).await {
            let _ = fs::remove_dir_all(&staging_root);
            let _ = fs::remove_file(&rollback_path);
            return Err(format!("PostgreSQL rollback dump failed: {error}"));
        }
    }

    let pre_restore_app = format!("{}.pre-restore-{}", install_dir.display(), ts);
    let pre_restore_data = format!("{}.pre-restore-{}", data_dir.display(), ts);
    if install_dir.exists() {
        fs::rename(install_dir, &pre_restore_app)
            .map_err(|error| format!("rename install dir aside: {error}"))?;
    }
    if data_dir.exists() {
        if let Err(error) = fs::rename(data_dir, &pre_restore_data) {
            let _ = fs::rename(&pre_restore_app, install_dir);
            let _ = fs::remove_dir_all(&staging_root);
            return Err(format!("rename data dir aside: {error}"));
        }
    }
    if let Err(error) = fs::rename(staging_root.join("app"), install_dir) {
        let _ = fs::rename(&pre_restore_app, install_dir);
        let _ = fs::rename(&pre_restore_data, data_dir);
        let _ = fs::remove_dir_all(&staging_root);
        return Err(format!("place restored install dir: {error}"));
    }
    if let Err(error) = fs::rename(staging_root.join("data"), data_dir) {
        let _ = fs::remove_dir_all(install_dir);
        let _ = fs::rename(&pre_restore_app, install_dir);
        let _ = fs::rename(&pre_restore_data, data_dir);
        let _ = fs::remove_dir_all(&staging_root);
        return Err(format!("place restored data dir: {error}"));
    }

    let live_dump = data_dir.join("postgresql.sql");
    if let Err(error) = restore_postgres_dump(&live_dump).await {
        let _ = fs::remove_dir_all(install_dir);
        let _ = fs::remove_dir_all(data_dir);
        let _ = fs::rename(&pre_restore_app, install_dir);
        let _ = fs::rename(&pre_restore_data, data_dir);
        if have_live_db {
            let _ = restore_postgres_dump(&rollback_path).await;
            let _ = fs::remove_file(&rollback_path);
        }
        let _ = fs::remove_dir_all(&staging_root);
        return Err(format!(
            "PostgreSQL restore failed; filesystem rollback was attempted: {error}"
        ));
    }
    let _ = fs::remove_file(&live_dump);
    if let Err(error) =
        crate::media_migrate::migrate_install_media_into_data_dir(install_dir, data_dir)
    {
        log::warn!("media root migration after CLI restore failed: {error}");
    }
    if have_live_db {
        let _ = fs::remove_file(&rollback_path);
    }
    let old_backups = StdPath::new(&pre_restore_data).join("backups");
    let new_backups = data_dir.join("backups");
    if old_backups.is_dir() && fs::symlink_metadata(&new_backups).is_err() {
        let _ = fs::rename(&old_backups, &new_backups);
    }
    let _ = fs::remove_dir_all(&staging_root);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn share_helper_requests_go_through_the_root_socket() {
        let dir = std::env::temp_dir().join(format!("screentra-share-sock-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("helper.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            stream.read_to_end(&mut request).await.unwrap();
            stream
                .write_all(br#"{"ok": true, "mounted": true, "mount_path": "/mnt/screentra-cast-backups/software", "error": null}"#)
                .await
                .unwrap();
            request
        });
        let payload = serde_json::to_vec(&ShareHelperRequest {
            operation: "status",
            kind: None,
            server: None,
            remote_path: None,
            username: None,
            password: None,
            domain: None,
        })
        .unwrap();
        let (success, stdout) = share_helper_exchange_socket(&socket, &payload)
            .await
            .unwrap();
        let response = parse_share_helper_output(success, &stdout).unwrap();
        assert!(response.mounted);
        assert_eq!(
            response.mount_path.as_deref(),
            Some(SOFTWARE_BACKUP_MANAGED_MOUNT_PATH)
        );
        let received = server.await.unwrap();
        assert_eq!(
            received, payload,
            "the helper must receive the JSON request and EOF"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn share_helper_errors_stay_generic() {
        let failed =
            br#"{"ok": false, "mounted": false, "mount_path": null, "error": "mount failed"}"#;
        assert_eq!(
            parse_share_helper_output(true, failed).err().as_deref(),
            Some("mount failed")
        );
        assert!(parse_share_helper_output(true, b"not json").is_err());
        assert!(
            parse_share_helper_output(true, &vec![b' '; SHARE_HELPER_MAX_RESPONSE + 1]).is_err()
        );
    }
    use axum::{
        body::to_bytes,
        http::{Request, StatusCode},
        routing::{post, put},
        Router,
    };
    use flate2::{write::GzEncoder, Compression};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;
    use tar::Builder;
    use tower::ServiceExt;

    fn test_root(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "screentra-backup-http-{label}-{}",
            uuid::Uuid::new_v4()
        ))
    }

    /// A new, empty PostgreSQL database (see `crate::test_db`) that the backup handlers' pg_dump
    /// and psql use through `SIGNAGE_DATABASE_URL` until this guard is dropped. Callers hold
    /// `PROCESS_ENV_TEST_LOCK`.
    struct BackupDatabase {
        store: std::sync::Arc<crate::postgres::PostgresStore>,
        url: String,
        old_url: Option<std::ffi::OsString>,
    }

    impl BackupDatabase {
        async fn new() -> Self {
            let url = crate::test_db::fresh_url().await;
            let store = std::sync::Arc::new(
                crate::postgres::PostgresStore::connect_url(&url)
                    .await
                    .expect("open backup test store"),
            );
            let old_url = std::env::var_os("SIGNAGE_DATABASE_URL");
            unsafe {
                std::env::set_var("SIGNAGE_DATABASE_URL", &url);
            }
            Self {
                store,
                url,
                old_url,
            }
        }

        fn repository(&self) -> BackupMetadataRepository {
            BackupMetadataRepository::Postgres(self.store.clone())
        }

        /// A new connection, for reading after a restore replaced the tables.
        async fn reopen(&self) -> crate::postgres::PostgresStore {
            crate::postgres::PostgresStore::connect_url(&self.url)
                .await
                .expect("reopen backup test store")
        }
    }

    impl Drop for BackupDatabase {
        fn drop(&mut self) {
            match self.old_url.take() {
                Some(value) => unsafe { std::env::set_var("SIGNAGE_DATABASE_URL", value) },
                None => unsafe { std::env::remove_var("SIGNAGE_DATABASE_URL") },
            }
        }
    }

    const TEST_DUMP: &[u8] = b"-- PostgreSQL database dump\nCREATE TABLE IF NOT EXISTS restore_marker (value text);\nINSERT INTO restore_marker VALUES ('restored');\n";

    fn append_test_file(builder: &mut Builder<GzEncoder<std::fs::File>>, path: &str, data: &[u8]) {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, path, data).unwrap();
    }

    #[test]
    fn software_backup_share_validation_requires_existing_writable_absolute_directory() {
        let root = test_root("software-share");
        std::fs::create_dir_all(&root).unwrap();
        assert!(validate_software_backup_share("relative/share", false).is_err());
        assert!(validate_software_backup_share(
            &root
                .join("..")
                .join(root.file_name().unwrap())
                .to_string_lossy(),
            false,
        )
        .is_err());
        assert!(validate_software_backup_share(&root.to_string_lossy(), true).is_ok());
        assert!(std::fs::read_dir(&root).unwrap().next().is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn software_backup_destination_round_trip_supports_local_remote_and_both() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let root = test_root("software-destination");
        std::fs::create_dir_all(&root).unwrap();
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &root);
        }
        for destination in [
            SoftwareBackupDestination::Local,
            SoftwareBackupDestination::Remote,
            SoftwareBackupDestination::Both,
        ] {
            let settings = SoftwareBackupSettings {
                share_path: None,
                share: SoftwareBackupShareConfig::default(),
                destination,
                last_backup: None,
            };
            save_software_backup_settings(&settings).unwrap();
            let loaded = load_software_backup_settings().unwrap();
            assert_eq!(loaded.destination.as_str(), destination.as_str());
        }
        let legacy = br#"{"share_path":null,"last_backup":null}"#;
        std::fs::write(software_backup_settings_path(), legacy).unwrap();
        assert_eq!(
            load_software_backup_settings()
                .unwrap()
                .destination
                .as_str(),
            "remote"
        );
        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn software_backup_copy_is_atomic_and_digest_checked() {
        let root = test_root("software-copy");
        let source = root.join("source.tar.gz");
        let local = root.join("local");
        let remote = root.join("remote");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::write(&source, b"signed software bundle bytes").unwrap();
        let digest = crate::version::sha256_of_file(&source).unwrap();
        copy_software_backup_to_destination(&source, &local, "backup.tar.gz", &digest).unwrap();
        copy_software_backup_to_destination(&source, &remote, "backup.tar.gz", &digest).unwrap();
        assert_eq!(
            std::fs::read(local.join("backup.tar.gz")).unwrap(),
            b"signed software bundle bytes"
        );
        assert_eq!(
            std::fs::read(remote.join("backup.tar.gz")).unwrap(),
            b"signed software bundle bytes"
        );
        assert!(std::fs::read_dir(&local).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".tmp-")));
        assert!(
            copy_software_backup_to_destination(&source, &local, "bad.tar.gz", "wrong").is_err()
        );
        assert!(!local.join("bad.tar.gz").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn software_backup_settings_round_trip_is_private_json() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let root = test_root("software-settings");
        std::fs::create_dir_all(&root).unwrap();
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &root);
        }
        let settings = SoftwareBackupSettings {
            share_path: Some("/mnt/signage-backups".to_string()),
            share: SoftwareBackupShareConfig::default(),
            destination: SoftwareBackupDestination::Remote,
            last_backup: None,
        };
        save_software_backup_settings(&settings).unwrap();
        assert_eq!(
            load_software_backup_settings().unwrap().share_path,
            settings.share_path
        );
        #[cfg(unix)]
        assert_eq!(
            std::fs::metadata(software_backup_settings_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn configured_service_target_allowlist_is_exact() {
        assert!(configured_service_target_allowed(
            "screentra-cast-server.service",
            "system"
        ));
        assert!(configured_service_target_allowed(
            "signage.service",
            "system"
        ));
        assert!(configured_service_target_allowed(
            "screentra-cast-server.service",
            "user"
        ));
        assert!(configured_service_target_allowed(
            "signage-server.service",
            "user"
        ));
        assert!(!configured_service_target_allowed(
            "../../tmp/evil.service",
            "system"
        ));
        assert!(!configured_service_target_allowed(
            "signage.service",
            "user"
        ));
        assert!(!configured_service_target_allowed(
            "signage.service",
            "SYSTEM"
        ));
    }

    #[test]
    fn backup_identifiers_are_bounded_and_control_free() {
        assert!(validate_backup_id("backup-1").is_ok());
        assert!(validate_backup_id("").is_err());
        assert!(validate_backup_id(&"x".repeat(MAX_BACKUP_ID_BYTES + 1)).is_err());
        assert!(validate_backup_id("backup\n1").is_err());
    }
    #[cfg(unix)]
    #[test]
    fn checked_backup_file_rejects_symlinks_and_outside_paths() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let root = test_root("checked-file");
        let data_dir = root.join("data");
        let backup_dir = data_dir.join("backups");
        std::fs::create_dir_all(&backup_dir).unwrap();
        let inside = backup_dir.join("inside.tar.gz");
        let outside = root.join("outside.tar.gz");
        std::fs::write(&inside, b"backup").unwrap();
        std::fs::write(&outside, b"outside").unwrap();
        std::os::unix::fs::symlink(&outside, backup_dir.join("redirect.tar.gz")).unwrap();

        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_dir);
        }
        assert_eq!(checked_backup_file(inside.to_str().unwrap()), Ok(true));
        assert!(checked_backup_file(outside.to_str().unwrap()).is_err());
        assert!(checked_backup_file(backup_dir.join("redirect.tar.gz").to_str().unwrap()).is_err());
        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn postgres_tool_environment_passes_credentials_via_environment() {
        let environment = postgres_tool_environment_from_url(
            "postgresql://backup%20user:secret%20password@example.test:5544/signage%20db",
        )
        .unwrap();
        assert!(environment.contains(&("PGHOST".to_string(), "example.test".to_string())));
        assert!(environment.contains(&("PGPORT".to_string(), "5544".to_string())));
        assert!(environment.contains(&("PGUSER".to_string(), "backup user".to_string())));
        assert!(environment.contains(&("PGPASSWORD".to_string(), "secret password".to_string())));
        assert!(environment.contains(&("PGDATABASE".to_string(), "signage db".to_string())));
    }

    #[test]
    fn postgres_tool_environment_accepts_installer_key_value_strings() {
        let socket = postgres_tool_environment_from_url(
            "host=/var/run/postgresql dbname=screentra_cast user=board",
        )
        .unwrap();
        assert!(socket.contains(&("PGHOST".to_string(), "/var/run/postgresql".to_string())));
        assert!(socket.contains(&("PGPORT".to_string(), "5432".to_string())));
        assert!(socket.contains(&("PGDATABASE".to_string(), "screentra_cast".to_string())));
        assert!(socket.contains(&("PGUSER".to_string(), "board".to_string())));
        assert!(!socket.iter().any(|(key, _)| key == "PGPASSWORD"));
        let tcp = postgres_tool_environment_from_url(
            "host=127.0.0.1 port=55432 user=postgres password='p w' dbname=t_1",
        )
        .unwrap();
        assert!(tcp.contains(&("PGPORT".to_string(), "55432".to_string())));
        assert!(tcp.contains(&("PGPASSWORD".to_string(), "p w".to_string())));
        assert!(postgres_tool_environment_from_url("host=/var/run/postgresql user=board").is_err());
        assert!(postgres_tool_environment_from_url("dbname=screentra_cast").is_err());
    }

    #[test]
    fn postgres_tool_environment_rejects_non_postgres_or_incomplete_urls() {
        assert!(postgres_tool_environment_from_url("sqlite:///tmp/signage.db").is_err());
        assert!(postgres_tool_environment_from_url("postgresql://user@/signage").is_err());
        assert!(postgres_tool_environment_from_url("postgresql://user@example.test").is_err());
        let socket_environment = postgres_tool_environment_from_url(
            "postgresql:///signage?host=%2Fvar%2Frun%2Fpostgresql",
        )
        .unwrap();
        assert!(
            socket_environment.contains(&("PGHOST".to_string(), "/var/run/postgresql".to_string()))
        );
    }
    #[tokio::test]
    async fn bounded_command_status_kills_timed_out_process() {
        let mut command = Command::new("python3");
        command.args(["-c", "import time; time.sleep(5)"]);
        let error = run_bounded_status(command, std::time::Duration::from_millis(50))
            .await
            .expect_err("timed-out command should be terminated");
        assert!(error.contains("command exceeded its timeout"));
    }

    #[test]
    fn postgres_dump_validator_accepts_pg_dump_header() {
        let path = test_root("postgres-dump-valid");
        std::fs::write(
            &path,
            b"-- PostgreSQL database dump\nSET statement_timeout = 0;\n",
        )
        .unwrap();
        assert!(validate_postgres_dump_file(&path).is_ok());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn postgres_dump_validator_rejects_routing_and_shell_commands() {
        for (label, command) in [
            ("connect", "\\connect other_db\n"),
            ("shell", "\\! id\n"),
            ("create", "CREATE DATABASE other_db;\n"),
            ("copy-program", "COPY users FROM PROGRAM 'id';\n"),
        ] {
            let path = test_root(&format!("postgres-dump-{label}"));
            std::fs::write(
                &path,
                format!("-- PostgreSQL database dump\n{command}").as_bytes(),
            )
            .unwrap();
            assert!(validate_postgres_dump_file(&path).is_err());
            std::fs::remove_file(path).unwrap();
        }
    }

    #[tokio::test]
    async fn create_http_backup_contains_addon_related_data() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let parent = test_root("create");
        let install_dir = parent.join("install");
        let data_dir = parent.join("data");
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::create_dir_all(data_dir.join("trusted-services/example.weather")).unwrap();
        std::fs::create_dir_all(data_dir.join("uploads/images")).unwrap();
        std::fs::create_dir_all(data_dir.join("trash")).unwrap();
        std::fs::write(install_dir.join("server"), b"server binary").unwrap();
        std::fs::write(data_dir.join("uploads/images/logo.png"), b"backed-up media").unwrap();
        std::fs::write(data_dir.join("trash/old.png"), b"backed-up trash").unwrap();
        std::fs::write(
            data_dir.join("trusted-services/example.weather/manifest.json"),
            b"staged manifest",
        )
        .unwrap();

        let database = BackupDatabase::new().await;
        database
            .store
            .set_addon_storage(
                "example.weather",
                "settings",
                "{\"units\":\"metric\"}",
                "2026-10-15T00:00:00Z",
            )
            .await
            .unwrap();
        let old_cwd = std::env::current_dir().unwrap();
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        std::env::set_current_dir(&install_dir).unwrap();
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_dir);
        }
        let app = Router::new()
            .route("/api/backups", post(create_backup))
            .with_state(database.repository());
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/backups")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();

        std::env::set_current_dir(old_cwd).unwrap();
        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }

        assert_eq!(
            status,
            StatusCode::OK,
            "body={}",
            String::from_utf8_lossy(&body)
        );
        let backup: crate::models::Backup = serde_json::from_slice(&body).unwrap();
        let archive_path = std::path::Path::new(&backup.file_path);
        assert!(archive_path.is_file());
        #[cfg(unix)]
        assert_eq!(
            std::fs::metadata(archive_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(safe_archive::archive_contains_path(
            archive_path,
            std::path::Path::new("app/server")
        )
        .unwrap());
        assert!(safe_archive::archive_contains_path(
            archive_path,
            std::path::Path::new("data/postgresql.sql")
        )
        .unwrap());
        assert!(safe_archive::archive_contains_path(
            archive_path,
            std::path::Path::new("data/backup-manifest.json")
        )
        .unwrap());
        assert!(safe_archive::archive_contains_path(
            archive_path,
            std::path::Path::new("data/uploads/images/logo.png")
        )
        .unwrap());
        assert!(safe_archive::archive_contains_path(
            archive_path,
            std::path::Path::new("data/trash/old.png")
        )
        .unwrap());
        assert!(!safe_archive::archive_contains_path(
            archive_path,
            std::path::Path::new("data/signage.db")
        )
        .unwrap());
        let extracted = parent.join("extracted");
        safe_archive::extract_tar_gz(archive_path, &extracted, 0).unwrap();
        let dump = std::fs::read_to_string(extracted.join("data/postgresql.sql")).unwrap();
        assert!(
            dump.contains("addon_storage") && dump.contains("example.weather"),
            "dump carries addon storage"
        );
        let manifest: crate::backup_manifest::BackupManifest = serde_json::from_slice(
            &std::fs::read(extracted.join("data/backup-manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.server_version, crate::version::VERSION);
        assert!(manifest
            .schema_migrations
            .iter()
            .any(|id| id == "0031_server_runtime_state"));
        assert_eq!(manifest.media_layout, "data_dir");
        assert_eq!(manifest.consistency_mode, "consistent_read_only");
        assert!(manifest.consistent_read_only);
        assert!(!manifest.created_at.is_empty());
        assert_eq!(backup.consistent_read_only, Some(true));
        assert!(safe_archive::archive_contains_path_prefix(
            archive_path,
            std::path::Path::new("data/trusted-services"),
        )
        .unwrap());
        assert_eq!(
            backup.size_bytes,
            std::fs::metadata(archive_path).unwrap().len()
        );
        let _ = std::fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn upload_http_registers_backup_without_restoring_it() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let parent = test_root("upload");
        let data_dir = parent.join("data");
        std::fs::create_dir_all(data_dir.join("backups")).unwrap();
        std::fs::write(data_dir.join("existing.txt"), b"existing data").unwrap();
        let archive_path = parent.join("source.tar.gz");
        let archive_file = std::fs::File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(archive_file, Compression::default());
        let mut builder = Builder::new(encoder);
        append_test_file(&mut builder, "app/server", b"uploaded server");
        append_test_file(&mut builder, "data/existing.txt", b"uploaded data");
        append_test_file(&mut builder, "data/postgresql.sql", TEST_DUMP);
        builder.into_inner().unwrap().finish().unwrap();
        let archive_bytes = std::fs::read(&archive_path).unwrap();

        let database = BackupDatabase::new().await;
        let db = database.store.clone();
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_dir);
        }
        let app = Router::new()
            .route("/api/backups/upload", put(upload_backup))
            .with_state(database.repository());
        let boundary = "backup-upload-boundary";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"uploaded.tar.gz\"\r\nContent-Type: application/gzip\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(&archive_bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/backups/upload")
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(axum::body::Body::from(body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let _ = to_bytes(response.into_body(), 1024).await.unwrap();
        let second_response = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/backups/upload")
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(axum::body::Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(second_response.status(), StatusCode::CREATED);

        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }

        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(
            std::fs::read(data_dir.join("existing.txt")).unwrap(),
            b"existing data"
        );
        assert_eq!(
            db.client_for_tests()
                .await
                .query_one("SELECT to_regclass('restore_marker') IS NULL", &[])
                .await
                .unwrap()
                .get::<_, bool>(0),
            true,
            "upload must not restore the dump"
        );
        let backups = db.list_backups().await.unwrap();
        assert_eq!(backups.len(), 2);
        assert!(std::path::Path::new(&backups[0].file_path).is_file());
        assert!(std::path::Path::new(&backups[1].file_path).is_file());
        #[cfg(unix)]
        {
            assert_eq!(
                std::fs::metadata(&backups[0].file_path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(&backups[1].file_path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        assert_ne!(backups[0].file_path, backups[1].file_path);
        assert_eq!(backups[0].size_bytes, archive_bytes.len() as u64);
        assert_eq!(backups[1].size_bytes, archive_bytes.len() as u64);
        let _ = std::fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn upload_http_rejects_invalid_archive_without_registering_it() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let parent = test_root("upload-invalid");
        let data_dir = parent.join("data");
        let backup_dir = data_dir.join("backups");
        std::fs::create_dir_all(&backup_dir).unwrap();
        let database = BackupDatabase::new().await;
        let db = database.store.clone();
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_dir);
        }
        let app = Router::new()
            .route("/api/backups/upload", put(upload_backup))
            .with_state(database.repository());
        let boundary = "invalid-backup-boundary";
        let body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"invalid.tar.gz\"\r\nContent-Type: application/gzip\r\n\r\nnot a tarball\r\n--{boundary}--\r\n"
        );
        let response = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/backups/upload")
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(axum::body::Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let _ = to_bytes(response.into_body(), 1024).await.unwrap();

        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(db.list_backups().await.unwrap().is_empty());
        assert!(std::fs::read_dir(&backup_dir).unwrap().next().is_none());
        let _ = std::fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn restore_http_confirmed_swaps_install_and_data_safely() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let parent = test_root("confirmed");
        let install_dir = parent.join("install");
        let data_dir = parent.join("data");
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::create_dir_all(data_dir.join("backups")).unwrap();
        std::fs::write(install_dir.join("old.txt"), b"old install").unwrap();
        std::fs::write(data_dir.join("notes.txt"), b"old data").unwrap();

        let archive_path = data_dir.join("backups/backup.tar.gz");
        let archive_file = std::fs::File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(archive_file, Compression::default());
        let mut builder = Builder::new(encoder);
        append_test_file(&mut builder, "app/restored.txt", b"restored install");
        append_test_file(&mut builder, "data/notes.txt", b"restored data");
        append_test_file(&mut builder, "data/postgresql.sql", TEST_DUMP);
        append_test_file(
            &mut builder,
            "data/trusted-services/example.weather/manifest.json",
            b"restored manifest",
        );
        builder.into_inner().unwrap().finish().unwrap();

        let database = BackupDatabase::new().await;
        database
            .store
            .insert_backup(&crate::models::Backup {
                id: "confirmed".to_string(),
                name: "Confirmed".to_string(),
                created_at: chrono::Utc::now().to_rfc3339(),
                file_path: archive_path.to_string_lossy().to_string(),
                size_bytes: std::fs::metadata(&archive_path).unwrap().len(),
                consistency_mode: None,
                consistent_read_only: None,
            })
            .await
            .unwrap();

        let old_cwd = std::env::current_dir().unwrap();
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        let old_service_name = std::env::var_os("SIGNAGE_SERVICE_NAME");
        let old_service_kind = std::env::var_os("SIGNAGE_SERVICE_KIND");
        std::env::set_current_dir(&install_dir).unwrap();
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_dir);
            std::env::set_var(
                "SIGNAGE_SERVICE_NAME",
                "screentra-cast-test-no-such.service",
            );
            std::env::set_var("SIGNAGE_SERVICE_KIND", "user");
        }
        let app = Router::new()
            .route("/api/backups/{id}", put(restore_backup))
            .with_state(database.repository());
        let response = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/backups/confirmed?confirm=true")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();

        std::env::set_current_dir(old_cwd).unwrap();
        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        if let Some(value) = old_service_name {
            unsafe {
                std::env::set_var("SIGNAGE_SERVICE_NAME", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_SERVICE_NAME");
            }
        }
        if let Some(value) = old_service_kind {
            unsafe {
                std::env::set_var("SIGNAGE_SERVICE_KIND", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_SERVICE_KIND");
            }
        }

        assert_eq!(
            status,
            StatusCode::OK,
            "body={}",
            String::from_utf8_lossy(&body)
        );
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["status"], "restored");
        assert_eq!(
            std::fs::read(install_dir.join("restored.txt")).unwrap(),
            b"restored install"
        );
        assert_eq!(
            std::fs::read(data_dir.join("notes.txt")).unwrap(),
            b"restored data"
        );
        let restored = database.reopen().await;
        let marker: String = restored
            .client_for_tests()
            .await
            .query_one("SELECT value FROM restore_marker", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(marker, "restored", "the PostgreSQL dump was restored");
        assert_eq!(
            std::fs::read(data_dir.join("trusted-services/example.weather/manifest.json")).unwrap(),
            b"restored manifest"
        );
        let pre_restore_dir = payload["result"]["pre_restore_dir"].as_str().unwrap();
        assert!(std::path::Path::new(pre_restore_dir).is_dir());
        let _ = std::fs::remove_dir_all(pre_restore_dir);
        let _ = std::fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn restore_legacy_layout_backup_moves_media_into_data_dir() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let parent = test_root("legacy-media");
        let install_dir = parent.join("install");
        let data_dir = parent.join("data");
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::create_dir_all(data_dir.join("backups")).unwrap();
        std::fs::write(install_dir.join("old.txt"), b"old install").unwrap();
        std::fs::write(data_dir.join("notes.txt"), b"old data").unwrap();

        let archive_path = data_dir.join("backups/backup.tar.gz");
        let archive_file = std::fs::File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(archive_file, Compression::default());
        let mut builder = Builder::new(encoder);
        append_test_file(&mut builder, "app/restored.txt", b"restored install");
        append_test_file(
            &mut builder,
            "app/uploads/images/legacy.png",
            b"legacy-media",
        );
        append_test_file(&mut builder, "app/trash/legacy-trash.png", b"legacy-trash");
        append_test_file(&mut builder, "data/notes.txt", b"restored data");
        append_test_file(&mut builder, "data/postgresql.sql", TEST_DUMP);
        builder.into_inner().unwrap().finish().unwrap();

        let database = BackupDatabase::new().await;
        database
            .store
            .insert_backup(&crate::models::Backup {
                id: "legacy-media".to_string(),
                name: "Legacy media".to_string(),
                created_at: chrono::Utc::now().to_rfc3339(),
                file_path: archive_path.to_string_lossy().to_string(),
                size_bytes: std::fs::metadata(&archive_path).unwrap().len(),
                consistency_mode: None,
                consistent_read_only: None,
            })
            .await
            .unwrap();

        let old_cwd = std::env::current_dir().unwrap();
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        let old_service_name = std::env::var_os("SIGNAGE_SERVICE_NAME");
        let old_service_kind = std::env::var_os("SIGNAGE_SERVICE_KIND");
        std::env::set_current_dir(&install_dir).unwrap();
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_dir);
            std::env::set_var(
                "SIGNAGE_SERVICE_NAME",
                "screentra-cast-test-no-such.service",
            );
            std::env::set_var("SIGNAGE_SERVICE_KIND", "user");
        }
        let app = Router::new()
            .route("/api/backups/{id}", put(restore_backup))
            .with_state(database.repository());
        let response = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/backups/legacy-media?confirm=true")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();

        std::env::set_current_dir(old_cwd).unwrap();
        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        if let Some(value) = old_service_name {
            unsafe {
                std::env::set_var("SIGNAGE_SERVICE_NAME", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_SERVICE_NAME");
            }
        }
        if let Some(value) = old_service_kind {
            unsafe {
                std::env::set_var("SIGNAGE_SERVICE_KIND", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_SERVICE_KIND");
            }
        }

        assert_eq!(
            status,
            StatusCode::OK,
            "body={}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(
            std::fs::read(data_dir.join("uploads/images/legacy.png")).unwrap(),
            b"legacy-media"
        );
        assert_eq!(
            std::fs::read(data_dir.join("trash/legacy-trash.png")).unwrap(),
            b"legacy-trash"
        );
        assert!(std::fs::symlink_metadata(install_dir.join("uploads")).is_err());
        assert!(std::fs::symlink_metadata(install_dir.join("trash")).is_err());
        let migrated_uploads = std::fs::read_dir(&install_dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("uploads.migrated-")
            });
        assert!(migrated_uploads, "legacy uploads should be renamed aside");
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let pre_restore_dir = payload["result"]["pre_restore_dir"].as_str().unwrap();
        let _ = std::fs::remove_dir_all(pre_restore_dir);
        let _ = std::fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn backup_http_create_and_restore_round_trips_addon_state() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let parent = test_root("round-trip");
        let install_dir = parent.join("install");
        let data_dir = parent.join("data");
        let trusted_dir = data_dir.join("trusted-services/example.weather");
        let runtime_dir = data_dir.join("trusted-service-runtime/example.weather");
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::create_dir_all(&trusted_dir).unwrap();
        std::fs::create_dir_all(&runtime_dir).unwrap();
        std::fs::write(install_dir.join("server"), b"original server").unwrap();
        std::fs::write(trusted_dir.join("manifest.json"), b"original manifest").unwrap();
        std::fs::write(
            trusted_dir.join("manifest.sig"),
            b"original manifest signature",
        )
        .unwrap();
        std::fs::write(trusted_dir.join("image.sig"), b"original image signature").unwrap();
        std::fs::write(trusted_dir.join("state.json"), b"{\"state\":\"staged\"}").unwrap();
        let original_runtime_record = serde_json::json!({
            "record_version": 1,
            "addon_id": "example.weather",
            "addon_version": "1.0.0",
            "image": "registry.example/weather",
            "image_digest": format!("sha256:{}", "a".repeat(64)),
            "capabilities": ["storage"],
            "storage_namespace": "example.weather",
            "api_namespace": "example.weather",
            "activation_instance": "activation-1",
            "state": "approved",
            "approved_by": "admin",
            "approved_at": "2026-10-15T00:00:00Z",
            "updated_at": "2026-10-15T00:00:00Z",
            "execution_enabled": false,
            "gates": [],
            "last_error": null
        });
        std::fs::write(
            runtime_dir.join("runtime.json"),
            serde_json::to_vec_pretty(&original_runtime_record).unwrap(),
        )
        .unwrap();

        let database = BackupDatabase::new().await;
        database
            .store
            .set_addon_storage(
                "example.weather",
                "settings",
                "{\"units\":\"metric\"}",
                "2026-10-15T00:00:00Z",
            )
            .await
            .unwrap();
        database
            .store
            .record_audit_event(
                Some("trusted-service"),
                Some("service"),
                "trusted_service_database",
                Some("example.weather"),
                "succeeded",
                Some("activation_instance=activation-1;operation=put"),
                "2026-10-15T00:00:01Z",
            )
            .await
            .unwrap();
        let old_cwd = std::env::current_dir().unwrap();
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        let old_service_name = std::env::var_os("SIGNAGE_SERVICE_NAME");
        let old_service_kind = std::env::var_os("SIGNAGE_SERVICE_KIND");
        std::env::set_current_dir(&install_dir).unwrap();
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_dir);
            std::env::set_var(
                "SIGNAGE_SERVICE_NAME",
                "screentra-cast-test-no-such.service",
            );
            std::env::set_var("SIGNAGE_SERVICE_KIND", "user");
        }

        let create_app = Router::new()
            .route("/api/backups", post(create_backup))
            .with_state(database.repository());
        let create_response = create_app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/backups")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_response.status(), StatusCode::OK);
        let backup: crate::models::Backup = serde_json::from_slice(
            &to_bytes(create_response.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();

        database
            .store
            .delete_addon_storage_namespace("example.weather")
            .await
            .unwrap();
        assert_eq!(
            database
                .store
                .get_addon_storage("example.weather", "settings")
                .await
                .unwrap(),
            None
        );
        std::fs::write(trusted_dir.join("manifest.json"), b"mutated manifest").unwrap();
        std::fs::remove_file(trusted_dir.join("manifest.sig")).unwrap();
        std::fs::remove_file(trusted_dir.join("image.sig")).unwrap();
        std::fs::remove_file(trusted_dir.join("state.json")).unwrap();
        std::fs::write(
            runtime_dir.join("runtime.json"),
            b"{\"state\":\"disabled\"}",
        )
        .unwrap();

        let restore_app = Router::new()
            .route("/api/backups/{id}", put(restore_backup))
            .with_state(database.repository());
        let restore_response = restore_app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/backups/{}?confirm=true", backup.id))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let restore_status = restore_response.status();
        let restore_body = to_bytes(restore_response.into_body(), 1024 * 1024)
            .await
            .unwrap();

        std::env::set_current_dir(old_cwd).unwrap();
        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        if let Some(value) = old_service_name {
            unsafe {
                std::env::set_var("SIGNAGE_SERVICE_NAME", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_SERVICE_NAME");
            }
        }
        if let Some(value) = old_service_kind {
            unsafe {
                std::env::set_var("SIGNAGE_SERVICE_KIND", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_SERVICE_KIND");
            }
        }

        assert_eq!(
            restore_status,
            StatusCode::OK,
            "body={}",
            String::from_utf8_lossy(&restore_body)
        );
        let restored_db = database.reopen().await;
        let storage = restored_db
            .get_addon_storage("example.weather", "settings")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(storage, "{\"units\":\"metric\"}");
        let audit_events = restored_db.list_audit_events(10).await.unwrap();
        assert!(audit_events.iter().any(|event| {
            event.event_type == "trusted_service_database"
                && event.target.as_deref() == Some("example.weather")
                && event.outcome == "succeeded"
                && event
                    .detail
                    .as_deref()
                    .unwrap_or("")
                    .contains("activation_instance=activation-1;operation=put")
        }));
        assert_eq!(
            std::fs::read(trusted_dir.join("manifest.json")).unwrap(),
            b"original manifest"
        );
        assert_eq!(
            std::fs::read(trusted_dir.join("manifest.sig")).unwrap(),
            b"original manifest signature"
        );
        assert_eq!(
            std::fs::read(trusted_dir.join("image.sig")).unwrap(),
            b"original image signature"
        );
        assert_eq!(
            std::fs::read(trusted_dir.join("state.json")).unwrap(),
            b"{\"state\":\"staged\"}"
        );
        assert!(!trusted_dir.join("active").exists());
        let restore_payload: serde_json::Value = serde_json::from_slice(&restore_body).unwrap();
        let pre_restore_dir = restore_payload["result"]["pre_restore_dir"]
            .as_str()
            .unwrap();
        let _ = std::fs::remove_dir_all(pre_restore_dir);
        let _ = std::fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn encrypted_backup_round_trips_and_needs_its_key() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let parent = test_root("encrypted-round-trip");
        let install_dir = parent.join("install");
        let data_dir = parent.join("data");
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::create_dir_all(data_dir.join("trusted-services")).unwrap();
        std::fs::create_dir_all(data_dir.join("esign/pdfs")).unwrap();
        std::fs::write(install_dir.join("server"), b"original server").unwrap();
        std::fs::write(data_dir.join("esign/pdfs/sealed.pdf"), b"%PDF-1.7 sealed").unwrap();
        // A hard-linked copy (as rollback snapshots made with `cp -al` leave behind) must not make the backup
        // unrestorable.
        std::fs::hard_link(
            data_dir.join("esign/pdfs/sealed.pdf"),
            install_dir.join("sealed-link.pdf"),
        )
        .unwrap();
        std::fs::set_permissions(
            data_dir.join("esign/pdfs"),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let key_file = parent.join("backup.key");
        std::fs::write(&key_file, "11".repeat(32)).unwrap();
        std::fs::set_permissions(
            &key_file,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .unwrap();

        let database = BackupDatabase::new().await;
        database
            .store
            .set_addon_storage(
                "example.weather",
                "settings",
                "{\"units\":\"metric\"}",
                "2026-10-15T00:00:00Z",
            )
            .await
            .unwrap();
        let old_cwd = std::env::current_dir().unwrap();
        let saved: Vec<(&str, Option<std::ffi::OsString>)> = [
            "SIGNAGE_DATA_DIR",
            "SIGNAGE_SERVICE_NAME",
            "SIGNAGE_SERVICE_KIND",
            crate::backup_crypto::KEY_FILE_ENV,
        ]
        .into_iter()
        .map(|k| (k, std::env::var_os(k)))
        .collect();
        std::env::set_current_dir(&install_dir).unwrap();
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_dir);
            std::env::set_var(
                "SIGNAGE_SERVICE_NAME",
                "screentra-cast-test-no-such.service",
            );
            std::env::set_var("SIGNAGE_SERVICE_KIND", "user");
            std::env::set_var(crate::backup_crypto::KEY_FILE_ENV, &key_file);
        }
        let app = Router::new()
            .route("/api/backups", post(create_backup))
            .route("/api/backups/{id}", put(restore_backup))
            .with_state(database.repository());
        let call = |method: &str, uri: String| {
            let app = app.clone();
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            async move {
                let r = app.oneshot(req).await.unwrap();
                let status = r.status();
                (status, to_bytes(r.into_body(), 1024 * 1024).await.unwrap())
            }
        };

        let (status, body) = call("POST", "/api/backups".into()).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let backup: crate::models::Backup = serde_json::from_slice(&body).unwrap();
        assert!(
            backup.file_path.ends_with(".tar.gz.enc"),
            "{}",
            backup.file_path
        );
        assert!(
            crate::backup_crypto::is_encrypted(std::path::Path::new(&backup.file_path)).unwrap()
        );
        let backup_dir = data_dir.join("backups");
        let names: Vec<String> = std::fs::read_dir(&backup_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            names
                .iter()
                .all(|n| n.ends_with(".enc") || n.ends_with(".enc.meta.json")),
            "no plaintext archive is left: {names:?}"
        );

        // Without the key the backup cannot be used.
        unsafe {
            std::env::remove_var(crate::backup_crypto::KEY_FILE_ENV);
        }
        let (status, body) = call("PUT", format!("/api/backups/{}?dry_run=true", backup.id)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(String::from_utf8_lossy(&body).contains("encrypted"));
        // With a different key it is refused too.
        let other = parent.join("other.key");
        std::fs::write(&other, "22".repeat(32)).unwrap();
        std::fs::set_permissions(&other, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
        unsafe {
            std::env::set_var(crate::backup_crypto::KEY_FILE_ENV, &other);
        }
        let (status, body) = call("PUT", format!("/api/backups/{}?dry_run=true", backup.id)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(String::from_utf8_lossy(&body).contains("different key"));

        // With the key: dry run sees the payload, and a confirmed restore brings the data back.
        unsafe {
            std::env::set_var(crate::backup_crypto::KEY_FILE_ENV, &key_file);
        }
        let (status, body) = call("PUT", format!("/api/backups/{}?dry_run=true", backup.id)).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let dry: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            dry["report"]["contains_postgresql_dump"],
            serde_json::json!(true),
            "{dry}"
        );
        database
            .store
            .delete_addon_storage_namespace("example.weather")
            .await
            .unwrap();
        std::fs::remove_file(data_dir.join("esign/pdfs/sealed.pdf")).unwrap();
        let (status, body) = call("PUT", format!("/api/backups/{}?confirm=true", backup.id)).await;

        std::env::set_current_dir(old_cwd).unwrap();
        for (k, v) in saved {
            unsafe {
                match v {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let restored_db = database.reopen().await;
        assert_eq!(
            restored_db
                .get_addon_storage("example.weather", "settings")
                .await
                .unwrap()
                .as_deref(),
            Some("{\"units\":\"metric\"}")
        );
        assert_eq!(
            std::fs::read(data_dir.join("esign/pdfs/sealed.pdf")).unwrap(),
            b"%PDF-1.7 sealed"
        );
        assert_eq!(
            std::fs::read(install_dir.join("sealed-link.pdf")).unwrap(),
            b"%PDF-1.7 sealed"
        );
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(
                &std::fs::metadata(data_dir.join("esign/pdfs"))
                    .unwrap()
                    .permissions()
            ) & 0o777,
            0o700,
            "private directories stay private after a restore"
        );
        assert!(
            std::path::Path::new(&backup.file_path).is_file(),
            "local backups survive the restore"
        );
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let pre_restore_dir = payload["result"]["pre_restore_dir"]
            .as_str()
            .unwrap()
            .to_string();
        // No decrypted copy is left anywhere.
        for dir in [
            data_dir.join("backups"),
            std::path::PathBuf::from(format!("{}/backups", data_dir.display())),
        ] {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for e in entries {
                    let n = e.unwrap().file_name().to_string_lossy().to_string();
                    assert!(
                        !n.starts_with(".decrypted-"),
                        "{n} left in {}",
                        dir.display()
                    );
                }
            }
        }
        let pre_data = std::path::PathBuf::from(
            pre_restore_dir.replace("install.pre-restore", "data.pre-restore"),
        );
        if let Ok(entries) = std::fs::read_dir(pre_data.join("backups")) {
            for e in entries {
                let n = e.unwrap().file_name().to_string_lossy().to_string();
                assert!(
                    !n.starts_with(".decrypted-"),
                    "{n} left in the pre-restore data"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&pre_restore_dir);
        let _ = std::fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn restore_http_dry_run_reports_addon_and_trusted_service_state() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let root = test_root("dry-run");
        let data_dir = root.join("data");
        std::fs::create_dir_all(data_dir.join("backups")).unwrap();
        let archive_path = data_dir.join("backups/backup.tar.gz");
        let archive_file = std::fs::File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(archive_file, Compression::default());
        let mut builder = Builder::new(encoder);
        append_test_file(&mut builder, "app/server", b"binary");
        append_test_file(&mut builder, "data/postgresql.sql", TEST_DUMP);
        append_test_file(
            &mut builder,
            "data/trusted-services/example.weather/manifest.json",
            b"manifest",
        );
        builder.into_inner().unwrap().finish().unwrap();

        let database = BackupDatabase::new().await;
        database
            .store
            .insert_backup(&crate::models::Backup {
                id: "dry-run".to_string(),
                name: "Dry run".to_string(),
                created_at: chrono::Utc::now().to_rfc3339(),
                file_path: archive_path.to_string_lossy().to_string(),
                size_bytes: std::fs::metadata(&archive_path).unwrap().len(),
                consistency_mode: None,
                consistent_read_only: None,
            })
            .await
            .unwrap();

        let old_cwd = std::env::current_dir().unwrap();
        let old_data_dir = std::env::var_os("SIGNAGE_DATA_DIR");
        std::env::set_current_dir(&root).unwrap();
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_dir);
        }
        let app = Router::new()
            .route("/api/backups/{id}", put(restore_backup))
            .with_state(database.repository());
        let response = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/backups/dry-run?dry_run=true")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["status"], "dry_run");
        assert_eq!(payload["report"]["contains_core_database"], true);
        assert_eq!(payload["report"]["contains_postgresql_dump"], true);
        assert_eq!(payload["report"]["contains_trusted_service_staging"], true);
        assert_eq!(payload["report"]["contains_backup_manifest"], false);
        let warnings = payload["report"]["warnings"].as_array().unwrap();
        assert!(
            warnings
                .iter()
                .any(|warning| warning.as_str().unwrap_or("").contains("legacy archive")),
            "dry-run should note a missing manifest: {warnings:?}"
        );

        std::env::set_current_dir(old_cwd).unwrap();
        if let Some(value) = old_data_dir {
            unsafe {
                std::env::set_var("SIGNAGE_DATA_DIR", value);
            }
        } else {
            unsafe {
                std::env::remove_var("SIGNAGE_DATA_DIR");
            }
        }
        let _ = std::fs::remove_dir_all(root);
    }

    struct EnvRestore {
        cwd: std::path::PathBuf,
        data_dir: Option<std::ffi::OsString>,
        listen: Option<std::ffi::OsString>,
        service_name: Option<std::ffi::OsString>,
        service_kind: Option<std::ffi::OsString>,
    }

    impl EnvRestore {
        fn capture() -> Self {
            Self {
                cwd: std::env::current_dir().unwrap(),
                data_dir: std::env::var_os("SIGNAGE_DATA_DIR"),
                listen: std::env::var_os("SIGNAGE_LISTEN_ADDR"),
                service_name: std::env::var_os("SIGNAGE_SERVICE_NAME"),
                service_kind: std::env::var_os("SIGNAGE_SERVICE_KIND"),
            }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.cwd);
            match &self.data_dir {
                Some(value) => unsafe { std::env::set_var("SIGNAGE_DATA_DIR", value) },
                None => unsafe { std::env::remove_var("SIGNAGE_DATA_DIR") },
            }
            match &self.listen {
                Some(value) => unsafe { std::env::set_var("SIGNAGE_LISTEN_ADDR", value) },
                None => unsafe { std::env::remove_var("SIGNAGE_LISTEN_ADDR") },
            }
            match &self.service_name {
                Some(value) => unsafe { std::env::set_var("SIGNAGE_SERVICE_NAME", value) },
                None => unsafe { std::env::remove_var("SIGNAGE_SERVICE_NAME") },
            }
            match &self.service_kind {
                Some(value) => unsafe { std::env::set_var("SIGNAGE_SERVICE_KIND", value) },
                None => unsafe { std::env::remove_var("SIGNAGE_SERVICE_KIND") },
            }
        }
    }

    fn isolate_backup_env(install_dir: &std::path::Path, data_dir: &std::path::Path) {
        std::fs::create_dir_all(install_dir).unwrap();
        std::fs::create_dir_all(data_dir.join("uploads")).unwrap();
        std::fs::create_dir_all(data_dir.join("trash")).unwrap();
        std::fs::create_dir_all(data_dir.join("backups")).unwrap();
        std::env::set_current_dir(install_dir).unwrap();
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", data_dir);
            std::env::set_var("SIGNAGE_LISTEN_ADDR", "127.0.0.1:1");
            std::env::set_var(
                "SIGNAGE_SERVICE_NAME",
                "screentra-cast-test-no-such.service",
            );
            std::env::set_var("SIGNAGE_SERVICE_KIND", "user");
        }
    }

    async fn post_create_backup(database: &BackupDatabase) -> (StatusCode, Vec<u8>) {
        let app = Router::new()
            .route("/api/backups", post(create_backup))
            .with_state(database.repository());
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/backups")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (status, body.to_vec())
    }

    #[tokio::test]
    async fn create_backup_enters_and_restores_read_only_when_previously_off() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let _maint = crate::maintenance::TestGuard::activate();
        let _restore = EnvRestore::capture();
        let parent = test_root("ro-off");
        let install_dir = parent.join("install");
        let data_dir = parent.join("data");
        isolate_backup_env(&install_dir, &data_dir);
        std::fs::write(install_dir.join("server"), b"server").unwrap();
        let database = BackupDatabase::new().await;
        assert!(!crate::maintenance::maintenance_read_only());

        let observer = tokio::spawn(async {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while std::time::Instant::now() < deadline {
                if crate::maintenance::backup_quiesce_active() {
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            false
        });
        let (status, body) = post_create_backup(&database).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "body={}",
            String::from_utf8_lossy(&body)
        );
        assert!(
            observer.await.unwrap(),
            "backup should enter read-only quiesce"
        );
        assert!(
            !crate::maintenance::maintenance_read_only(),
            "admin read-only must stay off after backup"
        );
        assert!(!crate::maintenance::backup_quiesce_active());
        let _ = std::fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn create_backup_preserves_read_only_when_previously_on() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let maint = crate::maintenance::TestGuard::activate();
        maint.enable(Some("scheduled maintenance"));
        let _restore = EnvRestore::capture();
        let parent = test_root("ro-on");
        let install_dir = parent.join("install");
        let data_dir = parent.join("data");
        isolate_backup_env(&install_dir, &data_dir);
        std::fs::write(install_dir.join("server"), b"server").unwrap();
        let database = BackupDatabase::new().await;
        assert!(crate::maintenance::maintenance_read_only());

        let (status, body) = post_create_backup(&database).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "body={}",
            String::from_utf8_lossy(&body)
        );
        assert!(
            crate::maintenance::maintenance_read_only(),
            "admin read-only must stay on after backup"
        );
        assert!(!crate::maintenance::backup_quiesce_active());
        let _ = std::fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn restore_rejects_unknown_future_schema_migrations() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _restore = EnvRestore::capture();
        let parent = test_root("future-schema");
        let install_dir = parent.join("install");
        let data_dir = parent.join("data");
        isolate_backup_env(&install_dir, &data_dir);
        std::fs::write(install_dir.join("old.txt"), b"old").unwrap();
        let manifest = serde_json::json!({
            "server_version": "9.9.9",
            "schema_migrations": ["0001_initial", "9999_future_schema"],
            "media_layout": "data_dir",
            "hash_migration_state": {
                "completed": false,
                "object_count": 0,
                "status": "pending"
            },
            "media_objects": [],
            "consistency_mode": "consistent_read_only",
            "consistent_read_only": true,
            "created_at": "2026-12-26T00:00:00Z"
        });
        let archive_path = data_dir.join("backups/backup.tar.gz");
        let archive_file = std::fs::File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(archive_file, Compression::default());
        let mut builder = Builder::new(encoder);
        append_test_file(&mut builder, "app/server", b"server");
        append_test_file(&mut builder, "data/postgresql.sql", TEST_DUMP);
        append_test_file(
            &mut builder,
            "data/backup-manifest.json",
            manifest.to_string().as_bytes(),
        );
        builder.into_inner().unwrap().finish().unwrap();

        let database = BackupDatabase::new().await;
        database
            .store
            .insert_backup(&crate::models::Backup {
                id: "future-schema".to_string(),
                name: "Future".to_string(),
                created_at: chrono::Utc::now().to_rfc3339(),
                file_path: archive_path.to_string_lossy().to_string(),
                size_bytes: std::fs::metadata(&archive_path).unwrap().len(),
                consistency_mode: None,
                consistent_read_only: None,
            })
            .await
            .unwrap();
        let app = Router::new()
            .route("/api/backups/{id}", put(restore_backup))
            .with_state(database.repository());
        let response = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/backups/future-schema?confirm=true")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "body={}",
            String::from_utf8_lossy(&body)
        );
        let message = String::from_utf8_lossy(&body);
        assert!(message.contains("9999_future_schema"), "{message}");
        assert!(message.contains("newer than this server"), "{message}");
        assert_eq!(std::fs::read(install_dir.join("old.txt")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn restore_rejects_media_sha256_mismatch() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _restore = EnvRestore::capture();
        let parent = test_root("sha-mismatch");
        let install_dir = parent.join("install");
        let data_dir = parent.join("data");
        isolate_backup_env(&install_dir, &data_dir);
        std::fs::write(install_dir.join("old.txt"), b"old").unwrap();
        let payload = b"original-bytes";
        let digest = {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(payload);
            hasher
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let stored = format!("{digest}.png");
        let manifest = serde_json::json!({
            "server_version": crate::version::VERSION,
            "schema_migrations": crate::postgres::known_schema_migration_ids(),
            "media_layout": "data_dir",
            "hash_migration_state": {
                "completed": true,
                "step": "hash-existing-media",
                "completed_at": "2026-12-26T00:00:00Z",
                "object_count": 1,
                "status": "completed"
            },
            "media_objects": [{
                "category": "images",
                "stored_name": stored,
                "sha256": digest,
                "size_bytes": payload.len()
            }],
            "consistency_mode": "consistent_read_only",
            "consistent_read_only": true,
            "created_at": "2026-12-26T00:00:00Z"
        });
        let archive_path = data_dir.join("backups/backup.tar.gz");
        let archive_file = std::fs::File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(archive_file, Compression::default());
        let mut builder = Builder::new(encoder);
        append_test_file(&mut builder, "app/server", b"server");
        append_test_file(&mut builder, "data/postgresql.sql", TEST_DUMP);
        append_test_file(
            &mut builder,
            &format!("data/uploads/images/{stored}"),
            b"tampered-bytes!",
        );
        append_test_file(
            &mut builder,
            "data/backup-manifest.json",
            manifest.to_string().as_bytes(),
        );
        builder.into_inner().unwrap().finish().unwrap();

        let database = BackupDatabase::new().await;
        database
            .store
            .insert_backup(&crate::models::Backup {
                id: "sha-mismatch".to_string(),
                name: "SHA".to_string(),
                created_at: chrono::Utc::now().to_rfc3339(),
                file_path: archive_path.to_string_lossy().to_string(),
                size_bytes: std::fs::metadata(&archive_path).unwrap().len(),
                consistency_mode: None,
                consistent_read_only: None,
            })
            .await
            .unwrap();
        let app = Router::new()
            .route("/api/backups/{id}", put(restore_backup))
            .with_state(database.repository());
        let response = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/backups/sha-mismatch?confirm=true")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "body={}",
            String::from_utf8_lossy(&body)
        );
        let message = String::from_utf8_lossy(&body);
        assert!(
            message.contains("SHA-256 mismatch") || message.contains("size mismatch"),
            "{message}"
        );
        assert_eq!(std::fs::read(install_dir.join("old.txt")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(parent);
    }

    #[tokio::test]
    async fn cli_backup_create_dry_run_and_restore_round_trip() {
        let _env_lock = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
        let _maint_lock = crate::maintenance::TEST_LOCK.lock().await;
        let _maint = crate::maintenance::TestGuard::activate();
        let _restore = EnvRestore::capture();
        let parent = test_root("cli-round-trip");
        let install_dir = parent.join("install");
        let data_dir = parent.join("data");
        let backup_dir = parent.join("cli-backups");
        isolate_backup_env(&install_dir, &data_dir);
        std::fs::write(install_dir.join("server"), b"live-server").unwrap();
        std::fs::write(data_dir.join("notes.txt"), b"live-notes").unwrap();
        let payload = b"cli-media";
        std::fs::create_dir_all(data_dir.join("uploads/images")).unwrap();
        std::fs::write(data_dir.join("uploads/images/cli.png"), payload).unwrap();
        let digest =
            crate::backup_manifest::sha256_file(&data_dir.join("uploads/images/cli.png")).unwrap();

        let database = BackupDatabase::new().await;
        database
            .store
            .upsert_media_object(&crate::media_catalog::MediaObject {
                category: "images".to_string(),
                stored_name: "cli.png".to_string(),
                sha256: digest.clone(),
                size_bytes: payload.len() as i64,
                content_type: Some("image/png".to_string()),
                created_at: "2026-12-26T00:00:00Z".to_string(),
            })
            .await
            .unwrap();
        database
            .store
            .set_addon_storage(
                "example.weather",
                "settings",
                "{\"units\":\"metric\"}",
                "2026-12-26T00:00:00Z",
            )
            .await
            .unwrap();

        let archive = run_cli_backup_create(&backup_dir)
            .await
            .expect("cli backup create");
        let archive_path = std::path::PathBuf::from(&archive);
        assert!(archive_path.is_file(), "{archive}");
        assert!(safe_archive::archive_contains_path(
            &archive_path,
            std::path::Path::new("data/backup-manifest.json")
        )
        .unwrap());
        let extracted = parent.join("extracted");
        safe_archive::extract_tar_gz(&archive_path, &extracted, 0).unwrap();
        let manifest: crate::backup_manifest::BackupManifest = serde_json::from_slice(
            &std::fs::read(extracted.join("data/backup-manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.media_objects.len(), 1);
        assert_eq!(manifest.media_objects[0].sha256, digest);
        assert_eq!(manifest.hash_migration_state.object_count, 1);

        let dry = run_cli_backup_restore(&archive_path, true)
            .await
            .expect("cli dry-run");
        assert!(dry.contains("dry-run"), "{dry}");
        assert!(dry.contains("data/backup-manifest.json"), "{dry}");
        assert!(
            dry.contains("no files or database rows were changed"),
            "{dry}"
        );
        assert_eq!(
            std::fs::read(data_dir.join("notes.txt")).unwrap(),
            b"live-notes"
        );

        std::fs::write(install_dir.join("server"), b"changed-server").unwrap();
        std::fs::write(data_dir.join("notes.txt"), b"changed-notes").unwrap();
        database
            .store
            .set_addon_storage(
                "example.weather",
                "settings",
                "{\"units\":\"imperial\"}",
                "2026-12-26T01:00:00Z",
            )
            .await
            .unwrap();

        let restored = run_cli_backup_restore(&archive_path, false)
            .await
            .expect("cli restore");
        assert!(restored.contains("restore completed"), "{restored}");
        assert_eq!(
            std::fs::read(install_dir.join("server")).unwrap(),
            b"live-server"
        );
        assert_eq!(
            std::fs::read(data_dir.join("notes.txt")).unwrap(),
            b"live-notes"
        );
        assert_eq!(
            std::fs::read(data_dir.join("uploads/images/cli.png")).unwrap(),
            payload
        );
        let reopened = database.reopen().await;
        let stored = reopened
            .get_addon_storage("example.weather", "settings")
            .await
            .unwrap();
        assert_eq!(stored.as_deref(), Some("{\"units\":\"metric\"}"));

        if let Ok(entries) = std::fs::read_dir(&parent) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.contains(".pre-restore-") {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
        let _ = std::fs::remove_dir_all(parent);
    }
}
