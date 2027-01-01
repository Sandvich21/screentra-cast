//! PostgreSQL repository: connection, schema migrations and every query the server runs.
//!
//! PostgreSQL is the only supported database. `SIGNAGE_DATABASE_URL` names the database; tests use
//! `TEST_DATABASE_URL` and one throwaway database per test (see `crate::test_db`).

/// Result of a checked column read (`Row::try_get`); a column type mismatch is an error, never a panic.
type PgResult<T> = Result<T, tokio_postgres::Error>;

/// Checked column reads for code that reports errors as strings.
trait RowColumns {
    fn col<'a, T: tokio_postgres::types::FromSql<'a>>(&'a self, index: usize) -> Result<T, String>;
}

impl RowColumns for tokio_postgres::Row {
    fn col<'a, T: tokio_postgres::types::FromSql<'a>>(&'a self, index: usize) -> Result<T, String> {
        self.try_get(index).map_err(|error| format!("read column {index}: {error}"))
    }
}

use crate::records::UserRecord;
use crate::schedule::{ScheduleDayWindow, ScheduleEntry};
use crate::models::{AddLayoutSetEntry, Backup, DisplayAssignment, DisplayState, Layout, LayoutFolder, LayoutRevision, LayoutSetEntry, LayoutSetSummary, LayoutSetWithItems, NewsFeed, ScheduleRun, AuditEvent, TemplateMeta, UpdateLayoutSetEntry, Widget, WidgetPreset, WidgetPresetAsset, WidgetPresetMeta, WidgetType};
use crate::records::{ClientAdminUser, ClientDisplayRecord, ClientDisplayRegistration, ClientRegistration};
use std::collections::HashSet;
use tokio_postgres::types::ToSql;
use tokio_postgres::Client;
use uuid::Uuid;

const MAX_TABLE_ROWS: u32 = 10_000;
const CLIENT_COMMAND_TTL_SECS: i64 = 180;
const UPDATE_CLIENT_COMMAND_TTL_SECS: i64 = 7 * 24 * 3600;
const MAX_CLIENT_COMMAND_TTL_SECS: i64 = 7 * 24 * 3600;
const MAX_QUEUED_CLIENT_COMMANDS: i64 = 32;
const MAX_CLIENT_COMMAND_HISTORY: i64 = 200;

fn default_client_command_ttl_seconds(action: &str) -> i64 {
    if action == "update_client" {
        UPDATE_CLIENT_COMMAND_TTL_SECS
    } else {
        CLIENT_COMMAND_TTL_SECS
    }
}

fn empty_to_none(value: Option<String>) -> Option<String> {
    value.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() { None } else { Some(trimmed.to_string()) }
    })
}

fn command_timestamp_expired(expires_at: &str, now: &str) -> bool {
    match (
        chrono::DateTime::parse_from_rfc3339(expires_at),
        chrono::DateTime::parse_from_rfc3339(now),
    ) {
        (Ok(expires), Ok(now)) => expires <= now,
        _ => expires_at <= now,
    }
}

fn command_expires_at(requested_at: &str, ttl_seconds: i64) -> String {
    chrono::DateTime::parse_from_rfc3339(requested_at)
        .map(|ts| {
            (ts.with_timezone(&chrono::Utc) + chrono::Duration::seconds(ttl_seconds)).to_rfc3339()
        })
        .unwrap_or_else(|_| {
            (chrono::Utc::now() + chrono::Duration::seconds(ttl_seconds)).to_rfc3339()
        })
}

/// One row from `client_command_log`.
#[derive(Debug, Clone)]
pub struct ClientCommandLogRow {
    pub id: String,
    pub client_id: String,
    pub action: String,
    pub payload: Option<String>,
    pub requested_by: Option<String>,
    pub requested_at: String,
    pub expires_at: String,
    pub delivered_at: Option<String>,
    pub finished_at: Option<String>,
    pub ok: Option<bool>,
    pub result_json: Option<String>,
}

/// One stored signed player-client release.
#[derive(Debug, Clone)]
pub struct ClientReleaseRow {
    pub id: String,
    pub version: String,
    pub release_tag: String,
    pub sha256: String,
    pub artifact_path: String,
    pub signature_path: String,
    pub uploaded_at: String,
    pub uploaded_by: Option<String>,
    pub notes: Option<String>,
}

/// One client update rollout.
#[derive(Debug, Clone)]
pub struct ClientRolloutRow {
    pub id: String,
    pub release_id: String,
    pub ring: String,
    pub state: String,
    pub started_at: Option<String>,
    pub bake_until: Option<String>,
    pub batch_percent: i32,
    pub site_filter: Option<String>,
    pub building_filter: Option<String>,
    pub paused_reason: Option<String>,
    pub created_by: Option<String>,
    pub updated_at: String,
}

/// Fleet client row used by ring targeting and rollout health checks.
#[derive(Debug, Clone)]
pub struct ClientUpdateTargetRow {
    pub id: String,
    pub update_ring: String,
    pub version: Option<String>,
    pub last_seen: String,
    pub enrolled: bool,
    pub is_virtual: bool,
    pub site: Option<String>,
    pub building: Option<String>,
    pub last_update_result: Option<String>,
}

fn client_release_from_row(row: &tokio_postgres::Row) -> Result<ClientReleaseRow, String> {
    Ok(ClientReleaseRow {
        id: row.col(0)?,
        version: row.col(1)?,
        release_tag: row.col(2)?,
        sha256: row.col(3)?,
        artifact_path: row.col(4)?,
        signature_path: row.col(5)?,
        uploaded_at: row.col(6)?,
        uploaded_by: row.col(7)?,
        notes: row.col(8)?,
    })
}

fn client_rollout_from_row(row: &tokio_postgres::Row) -> Result<ClientRolloutRow, String> {
    Ok(ClientRolloutRow {
        id: row.col(0)?,
        release_id: row.col(1)?,
        ring: row.col(2)?,
        state: row.col(3)?,
        started_at: row.col(4)?,
        bake_until: row.col(5)?,
        batch_percent: row.col(6)?,
        site_filter: row.col(7)?,
        building_filter: row.col(8)?,
        paused_reason: row.col(9)?,
        created_by: row.col(10)?,
        updated_at: row.col(11)?,
    })
}

/// One uploaded player diagnostics bundle.
#[derive(Debug, Clone)]
pub struct ClientDiagnosticsBundleRow {
    pub bundle_id: String,
    pub client_id: String,
    pub command_id: Option<String>,
    pub filename: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub created_at: String,
    pub expires_at: String,
    pub requested_by: Option<String>,
}

fn client_diagnostics_bundle_from_row(
    row: &tokio_postgres::Row,
) -> Result<ClientDiagnosticsBundleRow, String> {
    Ok(ClientDiagnosticsBundleRow {
        bundle_id: row.col(0)?,
        client_id: row.col(1)?,
        command_id: row.col(2)?,
        filename: row.col(3)?,
        size_bytes: row.col(4)?,
        sha256: row.col(5)?,
        created_at: row.col(6)?,
        expires_at: row.col(7)?,
        requested_by: row.col(8)?,
    })
}

fn client_command_log_from_row(row: &tokio_postgres::Row) -> Result<ClientCommandLogRow, String> {
    Ok(ClientCommandLogRow {
        id: row.col(0)?,
        client_id: row.col(1)?,
        action: row.col(2)?,
        payload: row.col(3)?,
        requested_by: row.col(4)?,
        requested_at: row.col(5)?,
        expires_at: row.col(6)?,
        delivered_at: row.col(7)?,
        finished_at: row.col(8)?,
        ok: row.col(9)?,
        result_json: row.col(10)?,
    })
}

const DATABASE_URL_ENV: &str = "SIGNAGE_DATABASE_URL";
const INITIAL_SCHEMA: &str = include_str!("../migrations/postgres/0001_initial.sql");
const RUNTIME_COLUMNS_MIGRATION: &str = include_str!("../migrations/postgres/0002_runtime_columns.sql");
const INTERACTIVE_DATA_MIGRATION: &str = include_str!("../migrations/postgres/0009_interactive_data.sql");
const ADDON_STORAGE_MIGRATION: &str = include_str!("../migrations/postgres/0003_addon_storage.sql");
const DISPLAY_SETTINGS_MIGRATION: &str = include_str!("../migrations/postgres/0004_schedule_display_settings.sql");
const SCHEDULE_END_ACTION_MIGRATION: &str = include_str!("../migrations/postgres/0005_schedule_end_action.sql");
const SCHEDULE_DAY_WINDOWS_MIGRATION: &str = include_str!("../migrations/postgres/0006_schedule_day_windows.sql");
const CLIENT_HEARTBEAT_CPU_TEMP_MIGRATION: &str =
    include_str!("../migrations/postgres/0007_client_heartbeat_cpu_temp.sql");
const CLIENT_DISPLAY_BLACKLIST_MIGRATION: &str =
    include_str!("../migrations/postgres/0008_client_display_blacklist.sql");
const SIGNER_EMAIL_LOWER_INDEX_MIGRATION: &str =
    include_str!("../migrations/postgres/0015_esign_signer_email_lower.sql");
const ESIGN_PDF_FILES_MIGRATION: &str = include_str!("../migrations/postgres/0016_esign_pdf_files.sql");
const GOOGLE_DIRECTORY_MIGRATION: &str = include_str!("../migrations/postgres/0017_google_directory.sql");
const OPEN_ENTRIES_MIGRATION: &str = include_str!("../migrations/postgres/0018_open_entries.sql");
const INTERACTIVE_THEME_MIGRATION: &str = include_str!("../migrations/postgres/0019_interactive_theme.sql");
const DIRECTORY_TABLES_MIGRATION: &str = include_str!("../migrations/postgres/0020_directory_tables.sql");
const RECORD_SORT_MIGRATION: &str = include_str!("../migrations/postgres/0021_record_sort.sql");
const DATA_TABLE_DELETION_GRACE_MIGRATION: &str = include_str!("../migrations/postgres/0022_data_table_deletion_grace.sql");
const DATA_REPORTING_MIGRATION: &str = include_str!("../migrations/postgres/0023_data_reporting.sql");
const LABEL_SIZES_MIGRATION: &str = include_str!("../migrations/postgres/0024_label_sizes.sql");
const PRINTERS_MIGRATION: &str = include_str!("../migrations/postgres/0025_printers.sql");
const LABEL_TEMPLATES_MIGRATION: &str = include_str!("../migrations/postgres/0026_label_templates.sql");
const PRINT_TRIGGERS_JOBS_MIGRATION: &str = include_str!("../migrations/postgres/0027_print_triggers_jobs.sql");
const PAGE_TEMPLATES_MIGRATION: &str = include_str!("../migrations/postgres/0028_page_templates.sql");
const MEDIA_OBJECTS_MIGRATION: &str = include_str!("../migrations/postgres/0029_media_objects.sql");
const CLIENT_ADDON_STATUS_MIGRATION: &str =
    include_str!("../migrations/postgres/0030_client_addon_status.sql");
const SERVER_RUNTIME_STATE_MIGRATION: &str =
    include_str!("../migrations/postgres/0031_server_runtime_state.sql");
const CLIENT_SITE_TAGS_MIGRATION: &str =
    include_str!("../migrations/postgres/0032_client_site_tags.sql");
const CLIENT_COMMAND_HISTORY_MIGRATION: &str =
    include_str!("../migrations/postgres/0033_client_command_history.sql");
const CONTENT_EXPIRY_MIGRATION: &str =
    include_str!("../migrations/postgres/0034_content_expiry.sql");
const CLIENT_DISPLAY_HEALTH_MIGRATION: &str =
    include_str!("../migrations/postgres/0035_client_display_health.sql");
const CLIENT_DIAGNOSTICS_BUNDLES_MIGRATION: &str =
    include_str!("../migrations/postgres/0036_client_diagnostics_bundles.sql");
const CLIENT_UPDATE_RINGS_MIGRATION: &str =
    include_str!("../migrations/postgres/0037_client_update_rings.sql");
const CLIENT_UPDATE_RESULTS_MIGRATION: &str =
    include_str!("../migrations/postgres/0038_client_update_results.sql");
const CLIENT_PREFETCH_STATUS_MIGRATION: &str =
    include_str!("../migrations/postgres/0039_client_prefetch_status.sql");
const EMERGENCY_ALERTS_MIGRATION: &str =
    include_str!("../migrations/postgres/0040_emergency_alerts.sql");
const EMERGENCY_WEBHOOKS_MIGRATION: &str =
    include_str!("../migrations/postgres/0041_emergency_webhooks.sql");
const USER_SCOPES_MIGRATION: &str =
    include_str!("../migrations/postgres/0042_user_scopes.sql");
const LAYOUT_APPROVALS_MIGRATION: &str =
    include_str!("../migrations/postgres/0043_layout_approvals.sql");
const EMERGENCY_CAP_FEEDS_MIGRATION: &str =
    include_str!("../migrations/postgres/0044_emergency_cap_feeds.sql");
const HALL_PASS_MIGRATION: &str = include_str!("../migrations/postgres/0045_hall_pass.sql");
const CAMERA_WIDGET_RTSP_MIGRATION: &str = include_str!("../migrations/postgres/0046_camera_widget_rtsp.sql");
const SHOW_EMERGENCY_PAGE_MIGRATION: &str =
    include_str!("../migrations/postgres/0047_show_emergency_page.sql");
const LINE_WIDGET_TO_SHAPE_MIGRATION: &str =
    include_str!("../migrations/postgres/0048_line_widget_to_shape.sql");
const REPAIR_CONVERTED_LINE_COLOR_MIGRATION: &str =
    include_str!("../migrations/postgres/0049_repair_converted_line_color.sql");
const NEWS_WIDGET_TO_EMBED_RSS_MIGRATION: &str =
    include_str!("../migrations/postgres/0050_news_widget_to_embed_rss.sql");
const DATA_TABLE_DISPLAY_ONLY_MIGRATION: &str =
    include_str!("../migrations/postgres/0051_data_table_display_only.sql");
const PRINTER_KIND_MIGRATION: &str =
    include_str!("../migrations/postgres/0052_printer_kind.sql");
const PAGE_SHEET_SIZES_MIGRATION: &str =
    include_str!("../migrations/postgres/0053_page_sheet_sizes.sql");
const PRINTER_CAPABILITIES_MIGRATION: &str =
    include_str!("../migrations/postgres/0054_printer_capabilities.sql");
const STANDARD_PRINT_JOBS_MIGRATION: &str =
    include_str!("../migrations/postgres/0055_standard_print_jobs.sql");
const PRINTER_COLOR_TOGGLE_MIGRATION: &str =
    include_str!("../migrations/postgres/0056_printer_color_toggle.sql");
// Legacy built-in e-sign schema (add-on removed in 0.1.20). These migrations are kept exactly as
// shipped so every server has the same migration history: upgraded servers already recorded them,
// fresh installs replay them and get the same (empty, unused) `esign_*` tables. No release drops
// those tables yet: a server upgrading straight from 0.1.16 or older may still hold signed documents
// there, and dropping them on upgrade would destroy them with no way back. Nothing reads them.
const ESIGN_MIGRATION: &str = include_str!("../migrations/postgres/0010_esign.sql");
const ESIGN_DRAFTS_MIGRATION: &str = include_str!("../migrations/postgres/0011_esign_drafts.sql");
const ESIGN_TEMPLATE_DRAFTS_MIGRATION: &str = include_str!("../migrations/postgres/0012_esign_template_drafts.sql");
const ESIGN_PHASE2_MIGRATION: &str = include_str!("../migrations/postgres/0013_esign_phase2.sql");
/// Ledger versions of the legacy e-sign schema (see above).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const LEGACY_ESIGN_MIGRATIONS: &[&str] = &["0010_esign", "0011_esign_drafts", "0012_esign_template_drafts", "0013_esign_phase2", "0015_esign_signer_email_lower", "0016_esign_pdf_files"];

pub fn configured_database_url() -> Result<String, String> {
    database_url_from(std::env::var(DATABASE_URL_ENV).ok())
}

fn database_url_from(value: Option<String>) -> Result<String, String> {
    let value = value
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("{DATABASE_URL_ENV} is not configured"))?;
    Ok(value)
}

/// Where the server's data lives, for the version page: `PostgreSQL <dbname> on <host>[:port]`.
/// Never includes the user name or password.
pub fn describe_configured_database() -> String {
    match configured_database_url() {
        Ok(url) => describe_database_url(&url),
        Err(_) => "PostgreSQL (SIGNAGE_DATABASE_URL not set)".to_string(),
    }
}

fn describe_database_url(url: &str) -> String {
    let Ok(config) = url.parse::<tokio_postgres::Config>() else {
        return "PostgreSQL (unparseable SIGNAGE_DATABASE_URL)".to_string();
    };
    let dbname = config.get_dbname().unwrap_or("(default database)");
    let host = config
        .get_hosts()
        .first()
        .map(|host| match host {
            tokio_postgres::config::Host::Tcp(name) => name.clone(),
            #[cfg(unix)]
            tokio_postgres::config::Host::Unix(path) => path.display().to_string(),
        })
        .unwrap_or_else(|| "localhost".to_string());
    match config.get_ports().first() {
        Some(port) if *port != 5432 => format!("PostgreSQL {dbname} on {host}:{port}"),
        _ => format!("PostgreSQL {dbname} on {host}"),
    }
}

/// TCP hosts in the connection config that are not loopback (their traffic would cross the network in clear text).
fn remote_tcp_hosts(config: &tokio_postgres::Config) -> Vec<String> {
    config
        .get_hosts()
        .iter()
        .filter_map(|host| match host {
            tokio_postgres::config::Host::Tcp(name) => Some(name.clone()),
            #[cfg(unix)]
            tokio_postgres::config::Host::Unix(_) => None,
        })
        .filter(|name| {
            let bare = name.trim_start_matches('[').trim_end_matches(']');
            !(bare.eq_ignore_ascii_case("localhost")
                || bare.parse::<std::net::IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false))
        })
        .collect()
}

/// Startup warning for a non-local PostgreSQL host whose traffic is not encrypted or whose certificate is not checked.
fn remote_connection_warning(remote: &[String], settings: &crate::db_tls::TlsSettings) -> Option<String> {
    use crate::db_tls::SslMode;
    if remote.is_empty() {
        return None;
    }
    let hosts = remote.join(", ");
    match settings.mode() {
        SslMode::Disable => Some(format!(
            "PostgreSQL host {hosts} is not local and the connection is not encrypted; set sslmode=verify-full with \
             sslrootcert (SIGNAGE_DATABASE_SSLMODE / SIGNAGE_DATABASE_SSLROOTCERT), use a Unix socket or localhost, \
             or tunnel the connection"
        )),
        SslMode::Prefer if settings.root_cert.is_none() => Some(format!(
            "PostgreSQL host {hosts}: sslmode=prefer may fall back to plain text and does not check the server \
             certificate; use sslmode=verify-full with sslrootcert"
        )),
        SslMode::Require if settings.root_cert.is_none() => Some(format!(
            "PostgreSQL host {hosts}: sslmode=require encrypts but does not check the server certificate; use \
             sslmode=verify-full with sslrootcert"
        )),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) fn remote_connection_warning_for_tests(remote: &[String], settings: &crate::db_tls::TlsSettings) -> Option<String> {
    remote_connection_warning(remote, settings)
}

fn persisted_layout_id(layout_id: &str) -> Option<&str> {
    (!layout_id.trim().is_empty()).then_some(layout_id)
}

async fn connect_url(url: &str) -> Result<Client, String> {
    let (config, connector, _) = crate::db_tls::config_and_connector(url)?;
    let (client, connection) = config
        .connect(connector)
        .await
        .map_err(|error| format!("PostgreSQL connection failed: {error}"))?;
    tokio::spawn(async move {
        if let Err(error) = connection.await {
            log::error!("PostgreSQL connection task stopped: {error}");
        }
    });
    Ok(client)
}

pub struct PostgresStore {
    /// Connection pool. Broken connections (e.g. after a PostgreSQL restart) are dropped on
    /// recycle and replaced, so the server recovers without being restarted; transactions take
    /// a pooled connection instead of opening a new one.
    pool: deadpool_postgres::Pool,
    /// Connection string used to open dedicated sessions (advisory locks) outside the pool.
    url: String,
}

const DEFAULT_POOL_SIZE: usize = 16;

fn pool_size_from(value: Option<String>) -> usize {
    value
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|size| (1..=256).contains(size))
        .unwrap_or(DEFAULT_POOL_SIZE)
}

pub(crate) fn build_pool(url: &str) -> Result<deadpool_postgres::Pool, String> {
    use deadpool_postgres::{ManagerConfig, RecyclingMethod, Runtime, Timeouts};
    let (config, connector, settings) = crate::db_tls::config_and_connector(url)?;
    let remote = remote_tcp_hosts(&config);
    if let Some(warning) = remote_connection_warning(&remote, &settings) {
        log::warn!("{warning}");
    }
    if connector.uses_tls() {
        log::info!("PostgreSQL connections use TLS (sslmode={})", settings.mode().as_str());
    }
    let manager = deadpool_postgres::Manager::from_config(
        config,
        connector,
        ManagerConfig { recycling_method: RecyclingMethod::Fast },
    );
    deadpool_postgres::Pool::builder(manager)
        .max_size(pool_size_from(std::env::var("SIGNAGE_DATABASE_POOL_SIZE").ok()))
        .timeouts(Timeouts {
            wait: Some(std::time::Duration::from_secs(30)),
            create: Some(std::time::Duration::from_secs(10)),
            recycle: Some(std::time::Duration::from_secs(5)),
        })
        .runtime(Runtime::Tokio1)
        .build()
        .map_err(|error| format!("PostgreSQL pool setup failed: {error}"))
}

impl PostgresStore {
    // ── Interactive data primitives (metadata + JSON records) ─────────────
    fn data_sql(sql: &str) -> String {
        crate::interactive_data::to_postgres_placeholders(sql)
    }

    fn data_params(params: &[crate::interactive_data::DVal]) -> Vec<Box<dyn ToSql + Sync + Send>> {
        params.iter().map(crate::interactive_data::DVal::to_postgres).collect()
    }

    pub(crate) async fn data_query(
        &self,
        sql: &str,
        params: &[crate::interactive_data::DVal],
    ) -> Result<Vec<Vec<crate::interactive_data::DVal>>, String> {
        let boxed = Self::data_params(params);
        let refs: Vec<&(dyn ToSql + Sync)> = boxed.iter().map(|value| value.as_ref() as &(dyn ToSql + Sync)).collect();
        let rows = self
            .db().await?
            .query(&Self::data_sql(sql), &refs)
            .await
            .map_err(|error| format!("data query: {error}"))?;
        Ok(rows.iter().map(crate::interactive_data::DVal::row_from_postgres).collect())
    }

    pub(crate) async fn data_exec(
        &self,
        sql: &str,
        params: &[crate::interactive_data::DVal],
    ) -> Result<u64, String> {
        let boxed = Self::data_params(params);
        let refs: Vec<&(dyn ToSql + Sync)> = boxed.iter().map(|value| value.as_ref() as &(dyn ToSql + Sync)).collect();
        self.db().await?
            .execute(&Self::data_sql(sql), &refs)
            .await
            .map_err(|error| format!("data exec: {error}"))
    }

    /// A pooled connection, for test assertions in other modules.
    #[cfg(test)]
    pub(crate) async fn client_for_tests(&self) -> deadpool_postgres::Object {
        self.db().await.expect("pooled test connection")
    }

    /// Connection string for dedicated sessions that must not come from the pool.
    pub(crate) fn database_url(&self) -> &str {
        &self.url
    }

    /// Take a connection from the pool (creating or replacing one as needed).
    pub(crate) async fn db(&self) -> Result<deadpool_postgres::Object, String> {
        self.pool
            .get()
            .await
            .map_err(|error| format!("PostgreSQL connection unavailable: {error}"))
    }

    pub(crate) async fn data_tx(
        &self,
        statements: &[crate::interactive_data::DStmt],
    ) -> Result<Vec<u64>, crate::interactive_data::TxError> {
        use crate::interactive_data::TxError;
        let mut client = self.db().await.map_err(TxError::Other)?;
        let tx = client
            .transaction()
            .await
            .map_err(|error| TxError::Other(format!("begin data transaction: {error}")))?;
        let mut counts = Vec::with_capacity(statements.len());
        for (index, statement) in statements.iter().enumerate() {
            let boxed = Self::data_params(&statement.params);
            let refs: Vec<&(dyn ToSql + Sync)> = boxed.iter().map(|value| value.as_ref() as &(dyn ToSql + Sync)).collect();
            let changed = tx
                .execute(&Self::data_sql(&statement.sql), &refs)
                .await
                .map_err(|error| TxError::Other(format!("data statement: {error}")))?;
            if statement.expect_rows && changed == 0 {
                return Err(TxError::Expectation(index));
            }
            counts.push(changed);
        }
        tx.commit()
            .await
            .map_err(|error| TxError::Other(format!("commit data transaction: {error}")))?;
        Ok(counts)
    }

    /// Connect to the database named by `SIGNAGE_DATABASE_URL`.
    pub async fn connect() -> Result<Self, String> {
        Self::connect_url(&configured_database_url()?).await
    }

    /// Connect to an explicit database (tests use one database per test).
    pub async fn connect_url(url: &str) -> Result<Self, String> {
        let store = Self {
            pool: build_pool(url)?,
            url: url.to_string(),
        };
        store
            .db()
            .await?
            .batch_execute(
                "ALTER TABLE client_command_cooldowns
                 ADD COLUMN IF NOT EXISTS burst_started_at text;
                 ALTER TABLE client_command_cooldowns
                 ADD COLUMN IF NOT EXISTS burst_count integer NOT NULL DEFAULT 0;
                 ALTER TABLE client_command_cooldowns
                 ADD COLUMN IF NOT EXISTS cooldown_until text;",
            )
            .await
            .map_err(|error| format!("migrate client command cooldowns: {error}"))?;
        Ok(store)
    }

    pub async fn set_addon_storage(
        &self,
        addon_id: &str,
        storage_key: &str,
        value_json: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        crate::addons::validate_addon_storage_namespace(addon_id)?;
        crate::addons::validate_addon_storage_key(storage_key)?;
        crate::addons::validate_addon_storage_value(value_json)?;
        if updated_at.is_empty() || updated_at.len() > 80 || updated_at.chars().any(|ch| ch.is_control()) {
            return Err("Invalid addon storage timestamp".to_string());
        }
        self.db().await?
            .execute(
                "INSERT INTO addon_storage (addon_id, storage_key, value_json, updated_at)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (addon_id, storage_key) DO UPDATE SET
                 value_json = EXCLUDED.value_json, updated_at = EXCLUDED.updated_at",
                &[&addon_id, &storage_key, &value_json, &updated_at],
            )
            .await
            .map(|_| ())
            .map_err(|error| format!("set addon storage: {error}"))
    }

    pub async fn get_addon_storage(
        &self,
        addon_id: &str,
        storage_key: &str,
    ) -> Result<Option<String>, String> {
        crate::addons::validate_addon_storage_namespace(addon_id)?;
        crate::addons::validate_addon_storage_key(storage_key)?;
        self.db().await?
            .query_opt(
                "SELECT value_json FROM addon_storage WHERE addon_id = $1 AND storage_key = $2",
                &[&addon_id, &storage_key],
            )
            .await
            .and_then(|row| row.map(|row| row.try_get(0)).transpose())
            .map_err(|error| format!("get addon storage: {error}"))
    }

    pub async fn delete_addon_storage(&self, addon_id: &str, storage_key: &str) -> Result<bool, String> {
        crate::addons::validate_addon_storage_namespace(addon_id)?;
        crate::addons::validate_addon_storage_key(storage_key)?;
        self.db().await?
            .execute(
                "DELETE FROM addon_storage WHERE addon_id = $1 AND storage_key = $2",
                &[&addon_id, &storage_key],
            )
            .await
            .map(|count| count > 0)
            .map_err(|error| format!("delete addon storage: {error}"))
    }

    pub async fn delete_addon_storage_namespace(&self, addon_id: &str) -> Result<u64, String> {
        crate::addons::validate_addon_storage_namespace(addon_id)?;
        self.db().await?
            .execute(
                "DELETE FROM addon_storage WHERE addon_id = $1",
                &[&addon_id],
            )
            .await
            .map_err(|error| format!("delete addon storage namespace: {error}"))
    }

    pub async fn list_addon_storage(
        &self,
        addon_id: &str,
    ) -> Result<Vec<(String, String, String)>, String> {
        crate::addons::validate_addon_storage_namespace(addon_id)?;
        self.db()
            .await?
            .query(
                "SELECT storage_key, value_json, updated_at FROM addon_storage WHERE addon_id = $1 ORDER BY storage_key",
                &[&addon_id],
            )
            .await
            .and_then(|rows| {
                rows.into_iter()
                    .map(|row| {
                        Ok((
                            row.try_get(0)?,
                            row.try_get(1)?,
                            row.try_get(2)?,
                        ))
                    })
                    .collect()
            })
            .map_err(|error| format!("list addon storage: {error}"))
    }

    fn validate_client_addon_status_row(
        client_id: &str,
        report_json: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        crate::addons::validate_client_status_client_id(client_id)
            .map_err(|error| error.to_string())?;
        if report_json.is_empty()
            || report_json.len() > crate::addons::MAX_CLIENT_STATUS_BYTES
            || serde_json::from_str::<serde_json::Value>(report_json).is_err()
        {
            return Err("Invalid client addon status payload".to_string());
        }
        if updated_at.is_empty() || updated_at.len() > 80 || updated_at.chars().any(|ch| ch.is_control())
        {
            return Err("Invalid client addon status timestamp".to_string());
        }
        Ok(())
    }

    pub async fn put_client_addon_status(
        &self,
        client_id: &str,
        report_json: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        Self::validate_client_addon_status_row(client_id, report_json, updated_at)?;
        self.db()
            .await?
            .execute(
                "INSERT INTO client_addon_status (client_id, report_json, updated_at)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (client_id) DO UPDATE SET
                 report_json = EXCLUDED.report_json, updated_at = EXCLUDED.updated_at",
                &[&client_id, &report_json, &updated_at],
            )
            .await
            .map(|_| ())
            .map_err(|error| format!("put client addon status: {error}"))
    }

    /// Insert a status row only when the client has none yet. Used by the
    /// one-time file import so a live Postgres row is never overwritten.
    pub async fn insert_client_addon_status_if_absent(
        &self,
        client_id: &str,
        report_json: &str,
        updated_at: &str,
    ) -> Result<bool, String> {
        Self::validate_client_addon_status_row(client_id, report_json, updated_at)?;
        self.db()
            .await?
            .execute(
                "INSERT INTO client_addon_status (client_id, report_json, updated_at)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (client_id) DO NOTHING",
                &[&client_id, &report_json, &updated_at],
            )
            .await
            .map(|count| count > 0)
            .map_err(|error| format!("insert client addon status: {error}"))
    }

    pub async fn get_client_addon_status(
        &self,
        client_id: &str,
    ) -> Result<Option<(String, String)>, String> {
        crate::addons::validate_client_status_client_id(client_id)
            .map_err(|error| error.to_string())?;
        self.db()
            .await?
            .query_opt(
                "SELECT report_json, updated_at FROM client_addon_status WHERE client_id = $1",
                &[&client_id],
            )
            .await
            .and_then(|row| {
                row.map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
                    .transpose()
            })
            .map_err(|error| format!("get client addon status: {error}"))
    }

    pub async fn list_client_addon_status(
        &self,
    ) -> Result<Vec<(String, String, String)>, String> {
        self.db()
            .await?
            .query(
                "SELECT client_id, report_json, updated_at FROM client_addon_status ORDER BY client_id",
                &[],
            )
            .await
            .and_then(|rows| {
                rows.into_iter()
                    .map(|row| Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?)))
                    .collect()
            })
            .map_err(|error| format!("list client addon status: {error}"))
    }

    fn validate_server_runtime_state_row(
        key: &str,
        value_json: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        if key.is_empty()
            || key.len() > 128
            || key.chars().any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err("Invalid server runtime state key".to_string());
        }
        if value_json.is_empty()
            || value_json.len() > 16 * 1024
            || serde_json::from_str::<serde_json::Value>(value_json).is_err()
        {
            return Err("Invalid server runtime state payload".to_string());
        }
        if updated_at.is_empty()
            || updated_at.len() > 80
            || updated_at.chars().any(|ch| ch.is_control())
        {
            return Err("Invalid server runtime state timestamp".to_string());
        }
        Ok(())
    }

    pub async fn put_server_runtime_state(
        &self,
        key: &str,
        value_json: &str,
        updated_at: &str,
    ) -> Result<(), String> {
        Self::validate_server_runtime_state_row(key, value_json, updated_at)?;
        self.db()
            .await?
            .execute(
                "INSERT INTO server_runtime_state (key, value_json, updated_at)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (key) DO UPDATE SET
                 value_json = EXCLUDED.value_json, updated_at = EXCLUDED.updated_at",
                &[&key, &value_json, &updated_at],
            )
            .await
            .map(|_| ())
            .map_err(|error| format!("put server runtime state: {error}"))
    }

    /// Insert a runtime-state row only when the key is absent. Returns true when a row was written.
    pub async fn insert_server_runtime_state_if_absent(
        &self,
        key: &str,
        value_json: &str,
        updated_at: &str,
    ) -> Result<bool, String> {
        Self::validate_server_runtime_state_row(key, value_json, updated_at)?;
        let written = self
            .db()
            .await?
            .execute(
                "INSERT INTO server_runtime_state (key, value_json, updated_at)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (key) DO NOTHING",
                &[&key, &value_json, &updated_at],
            )
            .await
            .map_err(|error| format!("insert server runtime state: {error}"))?;
        Ok(written > 0)
    }

    pub async fn get_server_runtime_state(
        &self,
        key: &str,
    ) -> Result<Option<(String, String)>, String> {
        if key.is_empty()
            || key.len() > 128
            || key.chars().any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err("Invalid server runtime state key".to_string());
        }
        self.db()
            .await?
            .query_opt(
                "SELECT value_json, updated_at FROM server_runtime_state WHERE key = $1",
                &[&key],
            )
            .await
            .and_then(|row| {
                row.map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
                    .transpose()
            })
            .map_err(|error| format!("get server runtime state: {error}"))
    }

    pub async fn delete_client_addon_status(&self, client_id: &str) -> Result<bool, String> {
        crate::addons::validate_client_status_client_id(client_id)
            .map_err(|error| error.to_string())?;
        self.db()
            .await?
            .execute(
                "DELETE FROM client_addon_status WHERE client_id = $1",
                &[&client_id],
            )
            .await
            .map(|count| count > 0)
            .map_err(|error| format!("delete client addon status: {error}"))
    }

    pub async fn insert_backup(&self, backup: &Backup) -> Result<(), String> {
        self.db().await?
            .execute(
                "INSERT INTO backups (id, name, created_at, file_path, size_bytes) VALUES ($1, $2, $3, $4, $5)",
                &[&backup.id, &backup.name, &backup.created_at, &backup.file_path, &(backup.size_bytes as i64)],
            )
            .await
            .map_err(|error| format!("insert backup: {error}"))?;
        Ok(())
    }

    pub async fn create_backup(&self, name: &str, file_path: &str, size_bytes: i64) -> Result<(), String> {
        let backup = Backup {
            id: Uuid::new_v4().to_string(),
            name: name.to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            file_path: file_path.to_string(),
            size_bytes: u64::try_from(size_bytes).map_err(|_| "backup size must not be negative".to_string())?,
            consistency_mode: None,
            consistent_read_only: None,
        };
        self.insert_backup(&backup).await
    }

    /// Ordered applied migration IDs from `schema_migrations`.
    pub async fn list_schema_migrations(&self) -> Result<Vec<String>, String> {
        let rows = self
            .db()
            .await?
            .query("SELECT version FROM schema_migrations ORDER BY version", &[])
            .await
            .map_err(|error| format!("list schema migrations: {error}"))?;
        rows.into_iter()
            .map(|row| row.try_get(0).map_err(|error| format!("read schema migration: {error}")))
            .collect()
    }

    pub async fn get_backup_file_path(&self, id: &str) -> Result<String, String> {
        self.db().await?
            .query_one("SELECT file_path FROM backups WHERE id = $1", &[&id])
            .await
            .and_then(|row| row.try_get(0))
            .map_err(|error| format!("get backup path: {error}"))
    }

    pub async fn list_backups(&self) -> Result<Vec<Backup>, String> {
        let rows = self
            .db().await?
            .query(
                "SELECT id, name, created_at, file_path, size_bytes FROM backups ORDER BY created_at DESC LIMIT 4096",
                &[],
            )
            .await
            .map_err(|error| format!("list backups: {error}"))?;
        rows.into_iter()
            .map(|row| {
                let size: i64 = row.try_get(4).map_err(|error| format!("read column 4: {error}"))?;
                let file_path: String = row.try_get(3).map_err(|error| format!("read column 3: {error}"))?;
                let (consistency_mode, consistent_read_only) =
                    crate::backup_manifest::read_backup_sidecar_metadata(&file_path);
                Ok(Backup {
                    id: row.try_get(0).map_err(|error| format!("read column 0: {error}"))?,
                    name: row.try_get(1).map_err(|error| format!("read column 1: {error}"))?,
                    created_at: row.try_get(2).map_err(|error| format!("read column 2: {error}"))?,
                    file_path,
                    size_bytes: u64::try_from(size).map_err(|_| "negative backup size".to_string())?,
                    consistency_mode,
                    consistent_read_only,
                })
            })
            .collect()
    }

    pub async fn delete_backup(&self, id: &str) -> Result<u64, String> {
        self.db().await?
            .execute("DELETE FROM backups WHERE id = $1", &[&id])
            .await
            .map_err(|error| format!("delete backup: {error}"))
    }

    pub async fn find_active_user_credentials(
        &self,
        username: &str,
    ) -> Result<Option<(String, String, String)>, String> {
        self.db().await?
            .query_opt(
                "SELECT username, role, password_hash FROM users WHERE lower(username)=lower($1) AND active=true",
                &[&username],
            )
            .await
            .and_then(|row| row.map(|row| Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?))).transpose())
            .map_err(|error| format!("find active user: {error}"))
    }

    pub async fn record_user_login(&self, username: &str, now: &str) -> Result<(), String> {
        self.db().await?
            .execute(
                "UPDATE users SET last_login_at=$1, updated_at=$1 WHERE username=$2",
                &[&now, &username],
            )
            .await
            .map(|_| ())
            .map_err(|error| format!("record user login: {error}"))
    }

    pub async fn get_user_account(
        &self,
        username: &str,
    ) -> Result<Option<(String, String, String, bool, Option<String>)>, String> {
        self.db().await?
            .query_opt(
                "SELECT username, display_name, role, active, google_email FROM users WHERE lower(username)=lower($1)",
                &[&username],
            )
            .await
            .and_then(|row| {
                row.map(|row| -> PgResult<_> {
                    Ok((
                        row.try_get(0)?,
                        row.try_get(1)?,
                        row.try_get(2)?,
                        row.try_get(3)?,
                        row.try_get(4)?,
                    ))
                })
                .transpose()
            })
            .map_err(|error| format!("get user account: {error}"))
    }

    pub async fn get_active_password_hash(&self, username: &str) -> Result<Option<String>, String> {
        self.db().await?
            .query_opt(
                "SELECT password_hash FROM users WHERE lower(username)=lower($1) AND active=true",
                &[&username],
            )
            .await
            .and_then(|row| row.map(|row| row.try_get(0)).transpose())
            .map_err(|error| format!("get password hash: {error}"))
    }

    pub async fn update_user_password(
        &self,
        username: &str,
        password_hash: &str,
        now: &str,
    ) -> Result<bool, String> {
        self.db().await?
            .execute(
                "UPDATE users SET password_hash=$1, updated_at=$2 WHERE lower(username)=lower($3)",
                &[&password_hash, &now, &username],
            )
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("update password: {error}"))
    }

    pub async fn clear_google_binding(&self, username: &str, now: &str) -> Result<bool, String> {
        self.db().await?
            .execute(
                "UPDATE users SET google_sub=NULL, google_email=NULL, updated_at=$1 WHERE lower(username)=lower($2)",
                &[&now, &username],
            )
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("clear Google binding: {error}"))
    }

    pub async fn bind_google_account(
        &self,
        username: &str,
        google_sub: &str,
        google_email: &str,
        now: &str,
    ) -> Result<bool, String> {
        self.db().await?
            .execute(
                "UPDATE users SET google_sub=$1, google_email=$2, updated_at=$3 WHERE lower(username)=lower($4)",
                &[&google_sub, &google_email, &now, &username],
            )
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("bind Google account: {error}"))
    }

    pub async fn find_active_google_user(
        &self,
        google_sub: &str,
    ) -> Result<Option<(String, String)>, String> {
        self.db().await?
            .query_opt(
                "SELECT username, role FROM users WHERE google_sub=$1 AND active=true",
                &[&google_sub],
            )
            .await
            .and_then(|row| row.map(|row| Ok((row.try_get(0)?, row.try_get(1)?))).transpose())
            .map_err(|error| format!("find Google user: {error}"))
    }

    pub async fn delete_user(&self, id: &str) -> Result<u64, String> {
        self.db().await?
            .execute("DELETE FROM users WHERE id = $1", &[&id])
            .await
            .map_err(|error| format!("delete user: {error}"))
    }

    pub async fn auth_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_auth_probe_{}", Uuid::new_v4());
        let username = format!("probe_{}", Uuid::new_v4());
        self.db().await?
            .execute(
                "INSERT INTO users (id, username, display_name, role, password_hash, active, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, true, $6, $6)",
                &[&id, &username, &"PostgreSQL Probe", &"admin", &"hash-one", &"1970-01-01T00:00:00Z"],
            )
            .await
            .map_err(|error| format!("seed auth probe: {error}"))?;
        let credentials = self
            .find_active_user_credentials(&username.to_uppercase())
            .await?
            .ok_or_else(|| "active credential lookup returned no row".to_string())?;
        if credentials.0 != username || credentials.2 != "hash-one" {
            return Err("active credential round-trip mismatch".into());
        }
        if !self
            .update_user_password(&username, "hash-two", "1970-01-01T00:00:01Z")
            .await?
        {
            return Err("password update affected no row".into());
        }
        self.record_user_login(&username, "1970-01-01T00:00:02Z")
            .await?;
        self.bind_google_account(
            &username,
            "probe-google-sub",
            "probe@example.invalid",
            "1970-01-01T00:00:03Z",
        )
        .await?;
        if self.find_active_google_user("probe-google-sub").await?.is_none() {
            return Err("Google binding lookup returned no row".into());
        }
        self.clear_google_binding(&username, "1970-01-01T00:00:04Z")
            .await?;
        if self.delete_user(&id).await? != 1 {
            return Err("auth probe cleanup affected the wrong number of rows".into());
        }
        Ok(())
    }

    pub async fn get_client_assignment(&self, client_id: &str) -> Result<Option<String>, String> {
        self.db().await?
            .query_opt("SELECT assigned_layout_id FROM clients WHERE id=$1", &[&client_id])
            .await
            .and_then(|row| row.map(|row| row.try_get::<_, Option<String>>(0)).transpose())
            .map(Option::flatten)
            .map_err(|error| format!("get client assignment: {error}"))
    }

    pub async fn set_client_assignment(
        &self,
        client_id: &str,
        layout_id: Option<&str>,
    ) -> Result<bool, String> {
        self.db().await?
            .execute(
                "UPDATE clients SET assigned_layout_id=$1 WHERE id=$2",
                &[&layout_id, &client_id],
            )
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("set client assignment: {error}"))
    }

    pub async fn bulk_set_client_assignment(
        &self,
        client_ids: &[String],
        layout_id: Option<&str>,
    ) -> Result<usize, String> {
        if client_ids.len() > MAX_TABLE_ROWS as usize {
            return Err("too many client ids".to_string());
        }
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client
            .transaction()
            .await
            .map_err(|error| format!("begin client assignment: {error}"))?;
        let mut count = 0usize;
        for client_id in client_ids {
            count += transaction
                .execute(
                    "UPDATE clients SET assigned_layout_id=$1 WHERE id=$2",
                    &[&layout_id, &client_id],
                )
                .await
                .map_err(|error| format!("bulk set client assignment: {error}"))?
                as usize;
        }
        transaction
            .commit()
            .await
            .map_err(|error| format!("commit client assignment: {error}"))?;
        Ok(count)
    }

    pub async fn get_client_theme(&self, client_id: &str) -> Result<Option<String>, String> {
        self.db().await?
            .query_opt("SELECT theme FROM clients WHERE id=$1", &[&client_id])
            .await
            .and_then(|row| row.map(|row| row.try_get::<_, Option<String>>(0)).transpose())
            .map(Option::flatten)
            .map_err(|error| format!("get client theme: {error}"))
    }

    pub async fn set_client_theme(&self, client_id: &str, theme: &str) -> Result<bool, String> {
        self.db().await?
            .execute(
                "UPDATE clients SET theme=$1 WHERE id=$2",
                &[&theme, &client_id],
            )
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("set client theme: {error}"))
    }

    pub async fn get_client_site_tags(
        &self,
        client_id: &str,
    ) -> Result<Option<(Option<String>, Option<String>)>, String> {
        self.db()
            .await?
            .query_opt(
                "SELECT site, building FROM clients WHERE id=$1",
                &[&client_id],
            )
            .await
            .and_then(|row| {
                row.map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
                    .transpose()
            })
            .map_err(|error| format!("get client site tags: {error}"))
    }

    pub async fn set_client_site_tags(
        &self,
        client_id: &str,
        site: Option<&str>,
        building: Option<&str>,
    ) -> Result<bool, String> {
        self.db()
            .await?
            .execute(
                "UPDATE clients SET site=$1, building=$2 WHERE id=$3",
                &[&site, &building, &client_id],
            )
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("set client site tags: {error}"))
    }

    pub async fn get_client_update_ring(&self, client_id: &str) -> Result<Option<String>, String> {
        self.db()
            .await?
            .query_opt("SELECT update_ring FROM clients WHERE id=$1", &[&client_id])
            .await
            .and_then(|row| row.map(|row| row.try_get(0)).transpose())
            .map_err(|error| format!("get client update ring: {error}"))
    }

    pub async fn set_client_update_ring(&self, client_id: &str, ring: &str) -> Result<bool, String> {
        self.db()
            .await?
            .execute(
                "UPDATE clients SET update_ring=$1 WHERE id=$2",
                &[&ring, &client_id],
            )
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("set client update ring: {error}"))
    }

    pub async fn list_client_update_rings(&self) -> Result<Vec<(String, String)>, String> {
        self.db()
            .await?
            .query("SELECT id, update_ring FROM clients LIMIT 10000", &[])
            .await
            .map_err(|error| format!("list client update rings: {error}"))?
            .into_iter()
            .map(|row| Ok((row.col(0)?, row.col(1)?)))
            .collect()
    }

    pub async fn list_client_update_targets(&self) -> Result<Vec<ClientUpdateTargetRow>, String> {
        self.db()
            .await?
            .query(
                "SELECT id, update_ring, version, last_seen, enrolled, is_virtual, site, building, last_update_result
                 FROM clients
                 ORDER BY id
                 LIMIT 10000",
                &[],
            )
            .await
            .map_err(|error| format!("list client update targets: {error}"))?
            .into_iter()
            .map(|row| {
                Ok(ClientUpdateTargetRow {
                    id: row.col(0)?,
                    update_ring: row.col(1)?,
                    version: row.col(2)?,
                    last_seen: row.col(3)?,
                    enrolled: row.col(4)?,
                    is_virtual: row.col(5)?,
                    site: row.col(6)?,
                    building: row.col(7)?,
                    last_update_result: row.col(8)?,
                })
            })
            .collect()
    }

    pub async fn list_client_prefetch_status(
        &self,
    ) -> Result<Vec<(String, Option<String>)>, String> {
        self.db()
            .await?
            .query(
                "SELECT id, prefetch_status FROM clients LIMIT 10000",
                &[],
            )
            .await
            .map_err(|error| format!("list client prefetch status: {error}"))?
            .into_iter()
            .map(|row| Ok((row.col(0)?, row.col(1)?)))
            .collect()
    }

    pub async fn persist_client_prefetch_status(
        &self,
        client_id: &str,
        status_json: &str,
        reported_at: &str,
    ) -> Result<(), String> {
        self.db()
            .await?
            .execute(
                "UPDATE clients SET prefetch_status=$1, prefetch_status_at=$2 WHERE id=$3",
                &[&status_json, &reported_at, &client_id],
            )
            .await
            .map_err(|error| format!("persist client prefetch status: {error}"))?;
        Ok(())
    }

    pub async fn list_client_last_update_results(
        &self,
    ) -> Result<Vec<(String, Option<String>)>, String> {
        self.db()
            .await?
            .query(
                "SELECT id, last_update_result FROM clients LIMIT 10000",
                &[],
            )
            .await
            .map_err(|error| format!("list client update results: {error}"))?
            .into_iter()
            .map(|row| Ok((row.col(0)?, row.col(1)?)))
            .collect()
    }

    pub async fn persist_client_update_result(
        &self,
        client_id: &str,
        result_json: &str,
        reported_at: &str,
        attempt_id: &str,
        rollout_id: Option<&str>,
        release_id: Option<&str>,
        command_id: Option<&str>,
        ok: Option<bool>,
        verified: Option<bool>,
        rolled_back: bool,
        from_version: Option<&str>,
        attempted_version: Option<&str>,
        reason: Option<&str>,
    ) -> Result<bool, String> {
        let db = self.db().await?;
        let previous: Option<String> = db
            .query_opt(
                "SELECT last_update_result FROM clients WHERE id=$1",
                &[&client_id],
            )
            .await
            .map_err(|error| format!("read client update result: {error}"))?
            .and_then(|row| row.try_get(0).ok())
            .flatten();
        if previous.as_deref() == Some(result_json) {
            return Ok(false);
        }
        db.execute(
            "UPDATE clients SET last_update_result=$1, last_update_result_at=$2 WHERE id=$3",
            &[&result_json, &reported_at, &client_id],
        )
        .await
        .map_err(|error| format!("persist client update result: {error}"))?;
        db.execute(
            "INSERT INTO client_update_attempts
                (id, client_id, rollout_id, release_id, command_id, ok, verified, rolled_back,
                 from_version, attempted_version, reason, reported_at, result_json)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)
             ON CONFLICT (id) DO NOTHING",
            &[
                &attempt_id,
                &client_id,
                &rollout_id,
                &release_id,
                &command_id,
                &ok,
                &verified,
                &rolled_back,
                &from_version,
                &attempted_version,
                &reason,
                &reported_at,
                &result_json,
            ],
        )
        .await
        .map_err(|error| format!("insert client update attempt: {error}"))?;
        Ok(true)
    }

    pub async fn find_client_id_by_auth_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<String>, String> {
        self.db()
            .await?
            .query_opt(
                "SELECT id FROM clients WHERE client_auth_token_hash=$1 LIMIT 1",
                &[&token_hash],
            )
            .await
            .and_then(|row| row.map(|row| row.try_get(0)).transpose())
            .map_err(|error| format!("find client by token hash: {error}"))
    }

    pub async fn insert_client_release(&self, row: &ClientReleaseRow) -> Result<(), String> {
        self.db()
            .await?
            .execute(
                "INSERT INTO client_releases
                 (id, version, release_tag, sha256, artifact_path, signature_path, uploaded_at, uploaded_by, notes)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
                &[
                    &row.id,
                    &row.version,
                    &row.release_tag,
                    &row.sha256,
                    &row.artifact_path,
                    &row.signature_path,
                    &row.uploaded_at,
                    &row.uploaded_by,
                    &row.notes,
                ],
            )
            .await
            .map_err(|error| format!("insert client release: {error}"))?;
        Ok(())
    }

    pub async fn list_client_releases(&self) -> Result<Vec<ClientReleaseRow>, String> {
        self.db()
            .await?
            .query(
                "SELECT id, version, release_tag, sha256, artifact_path, signature_path, uploaded_at, uploaded_by, notes
                 FROM client_releases
                 ORDER BY uploaded_at DESC, id DESC
                 LIMIT 500",
                &[],
            )
            .await
            .map_err(|error| format!("list client releases: {error}"))?
            .into_iter()
            .map(|row| client_release_from_row(&row))
            .collect()
    }

    pub async fn get_client_release(&self, id: &str) -> Result<Option<ClientReleaseRow>, String> {
        self.db()
            .await?
            .query_opt(
                "SELECT id, version, release_tag, sha256, artifact_path, signature_path, uploaded_at, uploaded_by, notes
                 FROM client_releases WHERE id=$1",
                &[&id],
            )
            .await
            .map_err(|error| format!("get client release: {error}"))?
            .map(|row| client_release_from_row(&row))
            .transpose()
    }

    pub async fn get_client_release_by_sha256(
        &self,
        sha256: &str,
    ) -> Result<Option<ClientReleaseRow>, String> {
        self.db()
            .await?
            .query_opt(
                "SELECT id, version, release_tag, sha256, artifact_path, signature_path, uploaded_at, uploaded_by, notes
                 FROM client_releases WHERE sha256=$1",
                &[&sha256],
            )
            .await
            .map_err(|error| format!("get client release by sha256: {error}"))?
            .map(|row| client_release_from_row(&row))
            .transpose()
    }

    pub async fn delete_client_release(&self, id: &str) -> Result<bool, String> {
        self.db()
            .await?
            .execute("DELETE FROM client_releases WHERE id=$1", &[&id])
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("delete client release: {error}"))
    }

    pub async fn release_referenced_by_active_rollout(&self, release_id: &str) -> Result<bool, String> {
        self.db()
            .await?
            .query_one(
                "SELECT EXISTS(
                    SELECT 1 FROM client_rollouts
                    WHERE release_id=$1
                      AND state NOT IN ('completed', 'cancelled')
                 )",
                &[&release_id],
            )
            .await
            .and_then(|row| row.try_get(0))
            .map_err(|error| format!("check release rollout references: {error}"))
    }

    pub async fn insert_client_rollout(&self, row: &ClientRolloutRow) -> Result<(), String> {
        self.db()
            .await?
            .execute(
                "INSERT INTO client_rollouts
                 (id, release_id, ring, state, started_at, bake_until, batch_percent,
                  site_filter, building_filter, paused_reason, created_by, updated_at)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
                &[
                    &row.id,
                    &row.release_id,
                    &row.ring,
                    &row.state,
                    &row.started_at,
                    &row.bake_until,
                    &row.batch_percent,
                    &row.site_filter,
                    &row.building_filter,
                    &row.paused_reason,
                    &row.created_by,
                    &row.updated_at,
                ],
            )
            .await
            .map_err(|error| format!("insert client rollout: {error}"))?;
        Ok(())
    }

    pub async fn update_client_rollout(&self, row: &ClientRolloutRow) -> Result<bool, String> {
        self.db()
            .await?
            .execute(
                "UPDATE client_rollouts SET
                    release_id=$2, ring=$3, state=$4, started_at=$5, bake_until=$6, batch_percent=$7,
                    site_filter=$8, building_filter=$9, paused_reason=$10, created_by=$11, updated_at=$12
                 WHERE id=$1",
                &[
                    &row.id,
                    &row.release_id,
                    &row.ring,
                    &row.state,
                    &row.started_at,
                    &row.bake_until,
                    &row.batch_percent,
                    &row.site_filter,
                    &row.building_filter,
                    &row.paused_reason,
                    &row.created_by,
                    &row.updated_at,
                ],
            )
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("update client rollout: {error}"))
    }

    pub async fn list_client_rollouts(&self) -> Result<Vec<ClientRolloutRow>, String> {
        self.db()
            .await?
            .query(
                "SELECT id, release_id, ring, state, started_at, bake_until, batch_percent,
                        site_filter, building_filter, paused_reason, created_by, updated_at
                 FROM client_rollouts
                 ORDER BY updated_at DESC, id DESC
                 LIMIT 200",
                &[],
            )
            .await
            .map_err(|error| format!("list client rollouts: {error}"))?
            .into_iter()
            .map(|row| client_rollout_from_row(&row))
            .collect()
    }

    pub async fn get_client_rollout(&self, id: &str) -> Result<Option<ClientRolloutRow>, String> {
        self.db()
            .await?
            .query_opt(
                "SELECT id, release_id, ring, state, started_at, bake_until, batch_percent,
                        site_filter, building_filter, paused_reason, created_by, updated_at
                 FROM client_rollouts WHERE id=$1",
                &[&id],
            )
            .await
            .map_err(|error| format!("get client rollout: {error}"))?
            .map(|row| client_rollout_from_row(&row))
            .transpose()
    }

    pub async fn get_active_client_rollout(&self) -> Result<Option<ClientRolloutRow>, String> {
        self.db()
            .await?
            .query_opt(
                "SELECT id, release_id, ring, state, started_at, bake_until, batch_percent,
                        site_filter, building_filter, paused_reason, created_by, updated_at
                 FROM client_rollouts
                 WHERE state NOT IN ('completed', 'cancelled', 'draft')
                 ORDER BY updated_at DESC
                 LIMIT 1",
                &[],
            )
            .await
            .map_err(|error| format!("get active client rollout: {error}"))?
            .map(|row| client_rollout_from_row(&row))
            .transpose()
    }

    pub async fn get_latest_completed_client_rollout(&self) -> Result<Option<ClientRolloutRow>, String> {
        self.db()
            .await?
            .query_opt(
                "SELECT id, release_id, ring, state, started_at, bake_until, batch_percent,
                        site_filter, building_filter, paused_reason, created_by, updated_at
                 FROM client_rollouts
                 WHERE state='completed'
                 ORDER BY updated_at DESC
                 LIMIT 1",
                &[],
            )
            .await
            .map_err(|error| format!("get completed client rollout: {error}"))?
            .map(|row| client_rollout_from_row(&row))
            .transpose()
    }

    /// Fill `clients.site` from a heartbeat hint only when the column is still
    /// NULL. Admin-assigned tags are never overwritten.
    pub async fn apply_client_site_hint(
        &self,
        client_id: &str,
        site: &str,
    ) -> Result<bool, String> {
        self.db()
            .await?
            .execute(
                "UPDATE clients SET site=$1 WHERE id=$2 AND site IS NULL",
                &[&site, &client_id],
            )
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("apply client site hint: {error}"))
    }

    pub async fn set_client_enrolled(&self, client_id: &str) -> Result<bool, String> {
        self.db().await?
            .execute(
                "UPDATE clients SET enrolled=true WHERE id=$1 AND is_virtual=false",
                &[&client_id],
            )
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("enroll client: {error}"))
    }

    pub async fn get_client_virtual_flag(&self, client_id: &str) -> Result<Option<bool>, String> {
        self.db().await?
            .query_opt("SELECT is_virtual FROM clients WHERE id=$1", &[&client_id])
            .await
            .and_then(|row| row.map(|row| row.try_get(0)).transpose())
            .map_err(|error| format!("get client virtual flag: {error}"))
    }

    pub async fn create_virtual_client(&self, id: &str, name: &str) -> Result<(), String> {
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client
            .transaction()
            .await
            .map_err(|error| format!("begin virtual client transaction: {error}"))?;
        let now = chrono::Utc::now().to_rfc3339();
        transaction
            .execute(
                "INSERT INTO clients (id,name,address,role,is_virtual,last_seen) VALUES ($1,$2,$3,$4,true,$5)",
                &[&id, &name, &"virtual", &"player", &now],
            )
            .await
            .map_err(|error| format!("create virtual client: {error}"))?;
        transaction
            .execute(
                "INSERT INTO client_displays (client_id,display_index,connector,label,width,height,refresh_rate,enabled,last_seen) VALUES ($1,0,$2,$3,$4,$5,$6,true,$7)",
                &[&id, &"Virtual-1", &format!("{name} display"), &1920i32, &1080i32, &60.0f64, &now],
            )
            .await
            .map_err(|error| format!("create virtual client display: {error}"))?;
        transaction
            .commit()
            .await
            .map_err(|error| format!("commit virtual client: {error}"))?;
        Ok(())
    }

    pub async fn get_virtual_client(&self, id: &str) -> Result<Option<(String, bool)>, String> {
        self.db().await?
            .query_opt("SELECT name,is_virtual FROM clients WHERE id=$1 AND is_virtual=true", &[&id])
            .await
            .and_then(|row| row.map(|row| Ok((row.try_get(0)?, row.try_get(1)?))).transpose())
            .map_err(|error| format!("get virtual client: {error}"))
    }

    pub async fn update_virtual_client_name(&self, id: &str, name: &str) -> Result<bool, String> {
        self.db().await?
            .execute("UPDATE clients SET name=$1 WHERE id=$2 AND is_virtual=true", &[&name, &id])
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("update virtual client name: {error}"))
    }

    pub async fn is_virtual_client(&self, id: &str) -> Result<bool, String> {
        self.db().await?
            .query_one("SELECT is_virtual FROM clients WHERE id=$1", &[&id])
            .await
            .and_then(|row| row.try_get(0))
            .map_err(|error| format!("get virtual client flag: {error}"))
    }

    pub async fn bulk_set_display_layout(&self, client_id: &str, layout_id: Option<&str>) -> Result<usize, String> {
        self.db().await?
            .execute("UPDATE client_displays SET assigned_layout_id=$1 WHERE client_id=$2", &[&layout_id, &client_id])
            .await
            .map(|rows| rows as usize)
            .map_err(|error| format!("bulk set display layout: {error}"))
    }

    pub async fn get_display_config(&self, client_id: &str, display_index: i64) -> Result<(Option<String>, String), String> {
        let index = i32::try_from(display_index).map_err(|_| "display index out of range".to_string())?;
        let display = self
            .db().await?
            .query_opt("SELECT assigned_layout_id,orientation FROM client_displays WHERE client_id=$1 AND display_index=$2", &[&client_id, &index])
            .await
            .map_err(|error| format!("get display config: {error}"))?;
        let (display_layout, orientation) = display
            .map(|row| -> PgResult<_> { Ok((row.try_get::<_, Option<String>>(0)?, row.try_get::<_, Option<String>>(1)?.unwrap_or_else(|| "normal".into()))) })
            .transpose()
            .map_err(|error| format!("get display config: {error}"))?
            .unwrap_or((None, "normal".into()));
        if display_layout.is_some() {
            return Ok((display_layout, orientation));
        }
        let client_layout = self
            .db().await?
            .query_opt("SELECT assigned_layout_id FROM clients WHERE id=$1", &[&client_id])
            .await
            .map_err(|error| format!("get client fallback layout: {error}"))?
            .map(|row| row.try_get::<_, Option<String>>(0))
            .transpose()
            .map_err(|error| format!("get client fallback layout: {error}"))?
            .flatten();
        Ok((client_layout, orientation))
    }

    pub async fn set_display_layout(&self, client_id: &str, display_index: i64, layout_id: Option<&str>) -> Result<usize, String> {
        let index = i32::try_from(display_index).map_err(|_| "display index out of range".to_string())?;
        self.db().await?
            .execute("UPDATE client_displays SET assigned_layout_id=$1 WHERE client_id=$2 AND display_index=$3", &[&layout_id, &client_id, &index])
            .await
            .map(|rows| rows as usize)
            .map_err(|error| format!("set display layout: {error}"))
    }

    pub async fn set_virtual_client_layout(&self, client_id: &str, layout_id: &str) -> Result<usize, String> {
        self.db().await?
            .execute("UPDATE clients SET assigned_layout_id=$1,active_layout_id=NULL WHERE id=$2 AND is_virtual=true", &[&layout_id, &client_id])
            .await
            .map(|rows| rows as usize)
            .map_err(|error| format!("set virtual client layout: {error}"))
    }

    pub async fn clear_client_display_command(&self, client_id: &str, display_index: i64) -> Result<usize, String> {
        let index = display_index.to_string();
        let targeted = self
            .db().await?
            .execute("DELETE FROM client_commands WHERE client_id=$1 AND payload IS NOT NULL AND (payload::jsonb ->> 'display_index')=$2", &[&client_id, &index])
            .await
            .map_err(|error| format!("clear targeted display command: {error}"))?;
        if targeted > 0 {
            let now = chrono::Utc::now().to_rfc3339();
            let _ = self
                .db()
                .await?
                .execute(
                    "UPDATE client_command_log SET expires_at=$2 WHERE client_id=$1 AND finished_at IS NULL AND delivered_at IS NULL AND payload IS NOT NULL AND (payload::jsonb ->> 'display_index')=$3",
                    &[&client_id, &now, &index],
                )
                .await;
            let _ = self.promote_next_client_command(&client_id).await;
            return Ok(targeted as usize);
        }
        self.clear_client_command(&client_id).await
    }

    pub async fn virtual_client_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_virtual_probe_{}", Uuid::new_v4());
        self.create_virtual_client(&id, "PostgreSQL virtual probe").await?;
        if self.get_virtual_client(&id).await? != Some(("PostgreSQL virtual probe".into(), true)) {
            return Err("virtual client creation mismatch".into());
        }
        if !self.update_virtual_client_name(&id, "Updated virtual probe").await? {
            return Err("virtual client update affected no rows".into());
        }
        if self.get_virtual_client(&id).await?.map(|value| value.0) != Some("Updated virtual probe".into()) {
            return Err("virtual client name update mismatch".into());
        }
        if !self.is_virtual_client(&id).await? {
            return Err("virtual client flag mismatch".into());
        }
        if self.set_virtual_client_layout(&id, "virtual-layout").await? != 1 || self.get_display_config(&id, 0).await?.0.as_deref() != Some("virtual-layout") {
            return Err("virtual client layout mismatch".into());
        }
        if self.set_display_layout(&id, 0, Some("display-layout")).await? != 1 || self.get_display_config(&id, 0).await?.0.as_deref() != Some("display-layout") {
            return Err("display layout assignment mismatch".into());
        }
        if self.bulk_set_display_layout(&id, None).await? != 1 || self.get_display_config(&id, 0).await?.0.as_deref() != Some("virtual-layout") {
            return Err("bulk display layout fallback mismatch".into());
        }
        self.queue_client_command(&id, "reload_layout", Some(r#"{"display_index":0}"#), &chrono::Utc::now().to_rfc3339(), Some("probe")).await?;
        if self.clear_client_display_command(&id, 0).await? != 1 || self.get_client_command(&id).await?.is_some() {
            return Err("targeted display command cleanup mismatch".into());
        }
        let deleted = self.db().await?.execute("DELETE FROM clients WHERE id=$1", &[&id]).await
            .map_err(|error| format!("clean virtual client probe: {error}"))?;
        if deleted != 1 {
            return Err(format!("expected one deleted virtual client, got {deleted}"));
        }
        let remaining_displays: i64 = self.db().await?.query_one(
            "SELECT count(*) FROM client_displays WHERE client_id=$1", &[&id]
        ).await.map_err(|error| format!("check virtual display cleanup: {error}"))?.col(0)?;
        if remaining_displays != 0 {
            return Err(format!("virtual client displays were not cascaded: {remaining_displays}"));
        }
        Ok(())
    }

    pub async fn session_state(&self, token: &str) -> Result<Option<bool>, String> {
        let now = chrono::Utc::now().timestamp();
        self.db().await?
            .query_opt(
                "SELECT revoked FROM sessions WHERE token=$1 AND expires_at>$2",
                &[&token, &now],
            )
            .await
            .and_then(|row| row.map(|row| row.try_get(0)).transpose())
            .map_err(|error| format!("check session state: {error}"))
    }

    pub async fn session_principal(
        &self,
        token: &str,
    ) -> Result<Option<(String, Option<String>, Option<bool>)>, String> {
        let now = chrono::Utc::now().timestamp();
        self.db().await?
            .query_opt(
                "SELECT s.username, u.role, u.active FROM sessions s LEFT JOIN users u ON lower(u.username)=lower(s.username) WHERE s.token=$1 AND s.expires_at>$2 AND s.revoked=false",
                &[&token, &now],
            )
            .await
            .and_then(|row| {
                row.map(|row| -> PgResult<_> {
                    Ok((
                        row.try_get(0)?,
                        row.try_get(1)?,
                        row.try_get(2)?,
                    ))
                })
                .transpose()
            })
            .map_err(|error| format!("get session principal: {error}"))
    }

    pub async fn revoke_session(&self, token: &str) -> Result<u64, String> {
        self.db().await?
            .execute("UPDATE sessions SET revoked=true WHERE token=$1", &[&token])
            .await
            .map_err(|error| format!("revoke session: {error}"))
    }

    pub async fn purge_expired_sessions(&self) -> Result<u64, String> {
        let now = chrono::Utc::now().timestamp();
        self.db().await?
            .execute("DELETE FROM sessions WHERE expires_at<$1", &[&now])
            .await
            .map_err(|error| format!("purge expired sessions: {error}"))
    }

    pub async fn create_session(&self, token: &str, username: &str, expires_at: i64) -> Result<(), String> {
        self.db().await?
            .execute(
                "INSERT INTO sessions (token,username,expires_at,revoked) VALUES ($1,$2,$3,false) ON CONFLICT(token) DO UPDATE SET username=EXCLUDED.username, expires_at=EXCLUDED.expires_at, revoked=false",
                &[&token, &username, &expires_at],
            )
            .await
            .map_err(|error| format!("create session: {error}"))?;
        Ok(())
    }

    pub async fn session_round_trip_probe(&self) -> Result<(), String> {
        let token = format!("__postgres_session_probe_{}", Uuid::new_v4());
        let expired = format!("__postgres_expired_session_probe_{}", Uuid::new_v4());
        let now = chrono::Utc::now().timestamp();
        self.create_session(&token, "postgres-session-probe", now + 3600).await?;
        if self.session_state(&token).await? != Some(false) {
            return Err("active session round-trip mismatch".into());
        }
        if self.revoke_session(&token).await? != 1 || self.session_state(&token).await? != Some(true) {
            return Err("revoked session round-trip mismatch".into());
        }
        self.create_session(&expired, "postgres-session-probe", now - 3600).await?;
        if self.purge_expired_sessions().await? != 1 {
            return Err("expired session purge count mismatch".into());
        }
        if self.session_state(&expired).await?.is_some() {
            return Err("expired session remained after purge".into());
        }
        let deleted = self.db().await?.execute("DELETE FROM sessions WHERE token=$1", &[&token]).await
            .map_err(|error| format!("clean session probe: {error}"))?;
        if deleted != 1 {
            return Err(format!("expected one session cleanup row, got {deleted}"));
        }
        Ok(())
    }

    pub async fn client_assignment_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_assignment_probe_{}", Uuid::new_v4());
        let client = ClientRegistration {
            id: id.clone(),
            name: "PostgreSQL assignment probe".into(),
            address: "127.0.0.1".into(),
            role: "player".into(),
            version: None,
            uptime_seconds: None,
            cpu_usage: None,
            cpu_temp: None,
            memory_used: None,
            memory_total: None,
            disk_used: None,
            disk_total: None,
            active_layout_id: None,
            last_seen: "1970-01-01T00:00:00Z".into(),
            last_command_result: None,
            last_command_at: None,
            installer_detected_max_displays: None,
            touch_binding: None,
            theme: None,
            max_displays: None,
            client_auth_token_hash: None,
        };
        self.register_client(&client, &[]).await?;
        if self.get_client_assignment(&id).await?.is_some() {
            return Err("new client assignment was not null".into());
        }
        if !self.set_client_assignment(&id, Some("layout-probe")).await? {
            return Err("setting client assignment affected no rows".into());
        }
        if self.get_client_assignment(&id).await?.as_deref() != Some("layout-probe") {
            return Err("client assignment round-trip mismatch".into());
        }
        if self.bulk_set_client_assignment(std::slice::from_ref(&id), None).await? != 1 {
            return Err("bulk client assignment affected the wrong number of rows".into());
        }
        if !self.set_client_theme(&id, "crimson").await? || self.get_client_theme(&id).await?.as_deref() != Some("crimson") {
            return Err("client theme round-trip mismatch".into());
        }
        if !self.set_client_enrolled(&id).await? || self.get_client_virtual_flag(&id).await? != Some(false) {
            return Err("client enrollment or virtual flag mismatch".into());
        }
        let deleted = self.db().await?.execute("DELETE FROM clients WHERE id=$1", &[&id]).await
            .map_err(|error| format!("clean assignment probe: {error}"))?;
        if deleted != 1 {
            return Err(format!("expected one deleted assignment probe row, got {deleted}"));
        }
        Ok(())
    }

    pub async fn publish_scene_assignments(
        &self,
        client_id: &str,
        assignments: &[(i64, Option<String>)],
    ) -> Result<usize, String> {
        if assignments.len() > MAX_TABLE_ROWS as usize {
            return Err("too many scene assignments".to_string());
        }
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client
            .transaction()
            .await
            .map_err(|error| format!("begin scene publish: {error}"))?;
        let mut updated = 0usize;
        for (display_index, layout_id) in assignments {
            let display_index = *display_index as i32;
            let layout_id = layout_id.as_deref();
            let params: [&(dyn ToSql + Sync); 3] = [&layout_id, &client_id, &display_index];
            updated += transaction
                .execute(
                    "UPDATE client_displays SET assigned_layout_id=$1 WHERE client_id=$2 AND display_index=$3",
                    &params,
                )
                .await
                .map_err(|error| format!("publish scene assignment: {error}"))?
                as usize;
        }
        transaction
            .commit()
            .await
            .map_err(|error| format!("commit scene publish: {error}"))?;
        Ok(updated)
    }

    pub async fn get_scene(
        &self,
        scene_id: &str,
    ) -> Result<Option<(String, String, Option<String>, String, String, Vec<(i64, Option<String>)>)>, String> {
        let Some(row) = self
            .db().await?
            .query_opt(
                "SELECT id, name, description, created_at, updated_at FROM scenes WHERE id=$1",
                &[&scene_id],
            )
            .await
            .map_err(|error| format!("get scene: {error}"))?
        else {
            return Ok(None);
        };
        let base = (|| -> PgResult<_> {
            Ok((
                row.try_get::<_, String>(0)?,
                row.try_get::<_, String>(1)?,
                row.try_get::<_, Option<String>>(2)?,
                row.try_get::<_, String>(3)?,
                row.try_get::<_, String>(4)?,
            ))
        })()
        .map_err(|error| format!("get scene: {error}"))?;
        let rows = self
            .db().await?
            .query(
                "SELECT display_index, layout_id FROM scene_display_layouts WHERE scene_id=$1 ORDER BY display_index ASC LIMIT 4096",
                &[&scene_id],
            )
            .await
            .map_err(|error| format!("get scene assignments: {error}"))?;
        let assignments = rows
            .into_iter()
            .map(|row| -> PgResult<_> { Ok((row.try_get::<_, i32>(0)? as i64, row.try_get::<_, Option<String>>(1)?)) })
            .collect::<PgResult<_>>()
            .map_err(|error| format!("get scene assignments: {error}"))?;
        Ok(Some((base.0, base.1, base.2, base.3, base.4, assignments)))
    }

    pub async fn list_scene_ids(&self) -> Result<Vec<String>, String> {
        self.db().await?
            .query("SELECT id FROM scenes ORDER BY updated_at DESC LIMIT 10000", &[])
            .await
            .and_then(|rows| rows.into_iter().map(|row| row.try_get(0)).collect())
            .map_err(|error| format!("list scenes: {error}"))
    }

    pub async fn save_scene(
        &self,
        id: &str,
        name: &str,
        description: Option<&str>,
        timestamp: &str,
        assignments: &[(i64, Option<String>)],
        update: bool,
    ) -> Result<bool, String> {
        if assignments.len() > MAX_TABLE_ROWS as usize {
            return Err("too many scene assignments".to_string());
        }
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client
            .transaction()
            .await
            .map_err(|error| format!("begin scene save: {error}"))?;
        let changed = if update {
            let params: [&(dyn ToSql + Sync); 4] = [&name, &description, &timestamp, &id];
            transaction
                .execute(
                    "UPDATE scenes SET name=$1, description=$2, updated_at=$3 WHERE id=$4",
                    &params,
                )
                .await
                .map_err(|error| format!("update scene: {error}"))?
        } else {
            let params: [&(dyn ToSql + Sync); 5] = [&id, &name, &description, &timestamp, &timestamp];
            transaction
                .execute(
                    "INSERT INTO scenes (id, name, description, created_at, updated_at) VALUES ($1,$2,$3,$4,$5)",
                    &params,
                )
                .await
                .map_err(|error| format!("create scene: {error}"))?
        };
        if changed == 0 {
            transaction
                .rollback()
                .await
                .map_err(|error| format!("rollback missing scene save: {error}"))?;
            return Ok(false);
        }
        transaction
            .execute("DELETE FROM scene_display_layouts WHERE scene_id=$1", &[&id])
            .await
            .map_err(|error| format!("replace scene assignments: {error}"))?;
        for (display_index, layout_id) in assignments {
            let display_index = *display_index as i32;
            let layout_id = layout_id.as_deref();
            let params: [&(dyn ToSql + Sync); 3] = [&id, &display_index, &layout_id];
            transaction
                .execute(
                    "INSERT INTO scene_display_layouts (scene_id, display_index, layout_id) VALUES ($1,$2,$3)",
                    &params,
                )
                .await
                .map_err(|error| format!("insert scene assignment: {error}"))?;
        }
        transaction
            .commit()
            .await
            .map_err(|error| format!("commit scene save: {error}"))?;
        Ok(true)
    }

    pub async fn delete_scene(&self, scene_id: &str) -> Result<usize, String> {
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client
            .transaction()
            .await
            .map_err(|error| format!("begin scene delete: {error}"))?;
        transaction
            .execute("DELETE FROM scene_display_layouts WHERE scene_id=$1", &[&scene_id])
            .await
            .map_err(|error| format!("delete scene assignments: {error}"))?;
        let deleted = transaction
            .execute("DELETE FROM scenes WHERE id=$1", &[&scene_id])
            .await
            .map_err(|error| format!("delete scene: {error}"))?;
        transaction
            .commit()
            .await
            .map_err(|error| format!("commit scene delete: {error}"))?;
        Ok(deleted as usize)
    }

    pub async fn scene_round_trip_probe(&self) -> Result<(), String> {
        let scene_id = format!("__postgres_scene_probe_{}", Uuid::new_v4());
        let layout_id = format!("__postgres_layout_probe_{}", Uuid::new_v4());
        self.db().await?
            .execute(
                "INSERT INTO layouts (id, name, created_at, updated_at) VALUES ($1,$2,$3,$4)",
                &[&layout_id, &"PostgreSQL layout probe", &"2026-01-01T00:00:00Z", &"2026-01-01T00:00:00Z"],
            )
            .await
            .map_err(|error| format!("create scene layout probe: {error}"))?;
        let assignments = vec![(0, Some(layout_id.clone())), (1, None)];
        if !self.save_scene(&scene_id, "PostgreSQL scene probe", Some("round trip"), "2026-01-01T00:00:00Z", &assignments, false).await? {
            return Err("scene create reported no change".into());
        }
        let scene = self.get_scene(&scene_id).await?.ok_or("saved scene missing")?;
        if scene.1 != "PostgreSQL scene probe" || scene.2.as_deref() != Some("round trip") || scene.5 != assignments {
            return Err("scene round-trip mismatch".into());
        }
        if !self.save_scene(&scene_id, "Updated scene", None, "2026-01-01T00:01:00Z", &[(0, None)], true).await? {
            return Err("scene update reported no change".into());
        }
        if !self.list_scene_ids().await?.contains(&scene_id) {
            return Err("saved scene was not listed".into());
        }
        let client_id = format!("__postgres_scene_client_{}", Uuid::new_v4());
        let client = ClientRegistration {
            id: client_id.clone(), name: "Scene probe client".into(), address: "127.0.0.1".into(), role: "player".into(),
            version: None, uptime_seconds: None, cpu_usage: None, cpu_temp: None, memory_used: None, memory_total: None,
            disk_used: None, disk_total: None, active_layout_id: None, last_seen: "1970-01-01T00:00:00Z".into(),
            last_command_result: None, last_command_at: None, installer_detected_max_displays: None,
            touch_binding: None, theme: None, max_displays: None,
            client_auth_token_hash: None,
        };
        self.register_client(&client, &[ClientDisplayRegistration { display_index: 0, connector: None, label: None, width: None, height: None, refresh_rate: None, enabled: None, last_error: None, display_key: None, gpu: None, gpu_driver: None, drm_device: None }]).await?;
        if self.publish_scene_assignments(&client_id, &[(0, Some(scene_id.clone()))]).await? != 1 {
            return Err("scene publish affected the wrong number of displays".into());
        }
        if self.delete_scene(&scene_id).await? != 1 || self.get_scene(&scene_id).await?.is_some() {
            return Err("scene deletion round-trip mismatch".into());
        }
        let deleted = self.db().await?.execute("DELETE FROM clients WHERE id=$1", &[&client_id]).await
            .map_err(|error| format!("clean scene client probe: {error}"))?;
        if deleted != 1 {
            return Err(format!("expected one deleted scene client probe row, got {deleted}"));
        }
        let deleted_layout = self.db().await?.execute("DELETE FROM layouts WHERE id=$1", &[&layout_id]).await
            .map_err(|error| format!("clean scene layout probe: {error}"))?;
        if deleted_layout != 1 {
            return Err(format!("expected one deleted scene layout probe row, got {deleted_layout}"));
        }
        Ok(())
    }

    pub async fn queue_client_command(
        &self,
        client_id: &str,
        action: &str,
        payload: Option<&str>,
        requested_at: &str,
        requested_by: Option<&str>,
    ) -> Result<(), String> {
        self.queue_client_command_with_ttl(
            client_id,
            action,
            payload,
            requested_at,
            requested_by,
            default_client_command_ttl_seconds(action),
        )
        .await
        .map(|_| ())
    }

    pub async fn queue_client_command_with_ttl(
        &self,
        client_id: &str,
        action: &str,
        payload: Option<&str>,
        requested_at: &str,
        requested_by: Option<&str>,
        ttl_seconds: i64,
    ) -> Result<String, String> {
        let burst_limit = crate::rate_limit::CLIENT_COMMAND_BURST_LIMIT;
        // `$6` is used in PostgreSQL as a double-precision interval multiplier.
        // Keep the policy constant integral for cooldown messages, but
        // bind the PostgreSQL parameter as f64 so tokio-postgres accepts float8.
        let cooldown_secs = crate::rate_limit::CLIENT_COMMAND_BURST_COOLDOWN_SECS as f64;
        let payload_param = payload.map(str::to_owned);
        let requested_by_param = requested_by.map(str::to_owned);
        let ttl_seconds = ttl_seconds.clamp(1, MAX_CLIENT_COMMAND_TTL_SECS);
        let expires_at = command_expires_at(requested_at, ttl_seconds);
        self.expire_stale_client_commands(client_id, requested_at).await?;
        let unfinished: i64 = self
            .db()
            .await?
            .query_one(
                "SELECT count(*) FROM client_command_log WHERE client_id=$1 AND finished_at IS NULL AND expires_at::timestamptz > $2::text::timestamptz",
                &[&client_id, &requested_at],
            )
            .await
            .map_err(|error| format!("count pending client commands: {error}"))?
            .col(0)?;
        if unfinished >= MAX_QUEUED_CLIENT_COMMANDS {
            return Err("command_queue_full".to_string());
        }
        let cooldown_rows = self
            .db()
            .await?
            .execute(
                r#"INSERT INTO client_command_cooldowns
                        (client_id, action, last_requested_at, burst_started_at, burst_count, cooldown_until)
                    VALUES ($1, $2, $3, NOW()::text, 1, NULL)
                    ON CONFLICT (client_id, action) DO UPDATE
                    SET last_requested_at = EXCLUDED.last_requested_at,
                        burst_started_at = CASE
                            WHEN client_command_cooldowns.burst_started_at IS NULL
                                 OR client_command_cooldowns.burst_started_at::timestamptz <= NOW() - ($5::double precision * interval '1 second')
                            THEN NOW()::text
                            ELSE client_command_cooldowns.burst_started_at
                        END,
                        burst_count = CASE
                            WHEN client_command_cooldowns.burst_started_at IS NULL
                                 OR client_command_cooldowns.burst_started_at::timestamptz <= NOW() - ($5::double precision * interval '1 second')
                            THEN 1
                            ELSE client_command_cooldowns.burst_count + 1
                        END,
                        cooldown_until = CASE
                            WHEN client_command_cooldowns.burst_started_at IS NULL
                                 OR client_command_cooldowns.burst_started_at::timestamptz <= NOW() - ($5::double precision * interval '1 second')
                            THEN NULL
                            WHEN client_command_cooldowns.burst_count + 1 >= $4::bigint
                            THEN (NOW() + ($5::double precision * interval '1 second'))::text
                            ELSE NULL
                        END
                    WHERE (client_command_cooldowns.cooldown_until IS NULL
                           OR client_command_cooldowns.cooldown_until::timestamptz <= NOW())
                      AND (client_command_cooldowns.burst_started_at IS NULL
                           OR client_command_cooldowns.burst_started_at::timestamptz <= NOW() - ($5::double precision * interval '1 second')
                           OR client_command_cooldowns.burst_count < $4::bigint)"#,
                &[
                    &client_id,
                    &action,
                    &requested_at,
                    &burst_limit,
                    &cooldown_secs,
                ],
            )
            .await
            .map_err(|error| {
                if let Some(db_error) = error.as_db_error() {
                    log::error!(
                        "client command queue database rejection client_id={} action={} sqlstate={} message={}",
                        client_id,
                        action,
                        db_error.code().code(),
                        db_error.message()
                    );
                } else {
                    log::error!(
                        "client command queue database transport failure client_id={} action={} error={}",
                        client_id,
                        action,
                        error
                    );
                }
                format!("queue client command: {error}")
            })?;
        if cooldown_rows == 0 {
            return Err(format!("cooldown:{cooldown_secs}"));
        }
        let command_id = Uuid::new_v4().to_string();
        self.db()
            .await?
            .execute(
                "INSERT INTO client_command_log (id, client_id, action, payload, requested_by, requested_at, expires_at) VALUES ($1,$2,$3,$4,$5,$6,$7)",
                &[
                    &command_id,
                    &client_id,
                    &action,
                    &payload_param,
                    &requested_by_param,
                    &requested_at,
                    &expires_at,
                ],
            )
            .await
            .map_err(|error| format!("record client command history: {error}"))?;
        self.promote_next_client_command(client_id).await?;
        Ok(command_id)
    }

    pub async fn get_client_command(
        &self,
        client_id: &str,
    ) -> Result<Option<(String, String, Option<String>, String, Option<String>)>, String> {
        self.db().await?
            .query_opt(
                "SELECT client_id, action, payload, requested_at, requested_by FROM client_commands WHERE client_id=$1",
                &[&client_id],
            )
            .await
            .and_then(|row| {
                row.map(|row| -> PgResult<_> {
                    Ok((
                        row.try_get(0)?,
                        row.try_get(1)?,
                        row.try_get::<_, Option<String>>(2)?,
                        row.try_get(3)?,
                        row.try_get::<_, Option<String>>(4)?,
                    ))
                })
                .transpose()
            })
            .map_err(|error| format!("get client command: {error}"))
    }

    pub async fn expire_stale_client_commands(
        &self,
        client_id: &str,
        now: &str,
    ) -> Result<usize, String> {
        let expired = self
            .db()
            .await?
            .execute(
                "UPDATE client_command_log SET expires_at=$2 WHERE client_id=$1 AND finished_at IS NULL AND expires_at::timestamptz <= $3::text::timestamptz",
                &[&client_id, &now, &now],
            )
            .await
            .map_err(|error| format!("expire client commands: {error}"))? as usize;
        if expired > 0 {
            self.db()
                .await?
                .execute(
                    "DELETE FROM client_commands WHERE client_id=$1 AND requested_at IN (SELECT requested_at FROM client_command_log WHERE client_id=$1 AND finished_at IS NULL AND expires_at::timestamptz <= $2::text::timestamptz)",
                    &[&client_id, &now],
                )
                .await
                .map_err(|error| format!("clear expired client command slot: {error}"))?;
            self.promote_next_client_command(client_id).await?;
        }
        Ok(expired)
    }

    pub async fn promote_next_client_command(&self, client_id: &str) -> Result<(), String> {
        if self.get_client_command(client_id).await?.is_some() {
            return Ok(());
        }
        let next = self
            .db()
            .await?
            .query_opt(
                "SELECT id, client_id, action, payload, requested_by, requested_at, expires_at, delivered_at, finished_at, ok, result_json
                 FROM client_command_log
                 WHERE client_id=$1 AND finished_at IS NULL AND delivered_at IS NULL AND expires_at::timestamptz > NOW()
                 ORDER BY requested_at ASC, id ASC
                 LIMIT 1",
                &[&client_id],
            )
            .await
            .map_err(|error| format!("select next client command: {error}"))?;
        let Some(row) = next else {
            return Ok(());
        };
        let command = client_command_log_from_row(&row)?;
        self.db()
            .await?
            .execute(
                "INSERT INTO client_commands (client_id, action, payload, requested_at, requested_by) VALUES ($1,$2,$3,$4,$5)
                 ON CONFLICT (client_id) DO NOTHING",
                &[
                    &command.client_id,
                    &command.action,
                    &command.payload,
                    &command.requested_at,
                    &command.requested_by,
                ],
            )
            .await
            .map_err(|error| format!("promote client command: {error}"))?;
        Ok(())
    }

    pub async fn claim_next_client_command(
        &self,
        client_id: &str,
        now: &str,
    ) -> Result<Option<ClientCommandLogRow>, String> {
        self.expire_stale_client_commands(client_id, now).await?;
        self.ensure_legacy_slot_logged(client_id).await?;
        self.promote_next_client_command(client_id).await?;
        let Some((_, action, payload, requested_at, requested_by)) =
            self.get_client_command(client_id).await?
        else {
            return Ok(None);
        };
        let existing = self
            .db()
            .await?
            .query_opt(
                "SELECT id, client_id, action, payload, requested_by, requested_at, expires_at, delivered_at, finished_at, ok, result_json
                 FROM client_command_log
                 WHERE client_id=$1 AND action=$2 AND requested_at=$3 AND finished_at IS NULL
                 ORDER BY requested_at ASC, id ASC
                 LIMIT 1",
                &[&client_id, &action, &requested_at],
            )
            .await
            .map_err(|error| format!("load claimed client command: {error}"))?;
        let mut command = if let Some(row) = existing {
            client_command_log_from_row(&row)?
        } else {
            let id = Uuid::new_v4().to_string();
            let expires_at = command_expires_at(&requested_at, default_client_command_ttl_seconds(&action));
            self.db()
                .await?
                .execute(
                    "INSERT INTO client_command_log (id, client_id, action, payload, requested_by, requested_at, expires_at) VALUES ($1,$2,$3,$4,$5,$6,$7)",
                    &[&id, &client_id, &action, &payload, &requested_by, &requested_at, &expires_at],
                )
                .await
                .map_err(|error| format!("backfill client command history: {error}"))?;
            ClientCommandLogRow {
                id,
                client_id: client_id.to_string(),
                action,
                payload,
                requested_by,
                requested_at,
                expires_at,
                delivered_at: None,
                finished_at: None,
                ok: None,
                result_json: None,
            }
        };
        if command_timestamp_expired(&command.expires_at, now) {
            self.expire_stale_client_commands(client_id, now).await?;
            let _ = self
                .db()
                .await?
                .execute(
                    "DELETE FROM client_commands WHERE client_id=$1 AND requested_at=$2",
                    &[&client_id, &command.requested_at],
                )
                .await;
            self.promote_next_client_command(client_id).await?;
            return Ok(None);
        }
        if command.delivered_at.is_none() {
            self.db()
                .await?
                .execute(
                    "UPDATE client_command_log SET delivered_at=$2 WHERE id=$1 AND delivered_at IS NULL",
                    &[&command.id, &now],
                )
                .await
                .map_err(|error| format!("mark client command delivered: {error}"))?;
            command.delivered_at = Some(now.to_string());
        }
        Ok(Some(command))
    }

    async fn ensure_legacy_slot_logged(&self, client_id: &str) -> Result<(), String> {
        let Some((_, action, payload, requested_at, requested_by)) =
            self.get_client_command(client_id).await?
        else {
            return Ok(());
        };
        let exists = self
            .db()
            .await?
            .query_opt(
                "SELECT 1 FROM client_command_log WHERE client_id=$1 AND action=$2 AND requested_at=$3",
                &[&client_id, &action, &requested_at],
            )
            .await
            .map_err(|error| format!("check legacy client command history: {error}"))?
            .is_some();
        if exists {
            return Ok(());
        }
        let id = Uuid::new_v4().to_string();
        let expires_at = command_expires_at(&requested_at, default_client_command_ttl_seconds(&action));
        self.db()
            .await?
            .execute(
                "INSERT INTO client_command_log (id, client_id, action, payload, requested_by, requested_at, expires_at) VALUES ($1,$2,$3,$4,$5,$6,$7)",
                &[&id, &client_id, &action, &payload, &requested_by, &requested_at, &expires_at],
            )
            .await
            .map_err(|error| format!("backfill legacy client command: {error}"))?;
        Ok(())
    }

    pub async fn finish_client_command_result(
        &self,
        client_id: &str,
        command_id: Option<&str>,
        ok: bool,
        result_json: &str,
        finished_at: &str,
    ) -> Result<Option<String>, String> {
        let target_id = if let Some(command_id) = command_id.filter(|value| !value.is_empty()) {
            self.db()
                .await?
                .query_opt(
                    "SELECT id FROM client_command_log WHERE client_id=$1 AND id=$2",
                    &[&client_id, &command_id],
                )
                .await
                .map_err(|error| format!("lookup client command result: {error}"))?
                .map(|row| row.col::<String>(0))
                .transpose()?
        } else {
            None
        };
        let target_id = if target_id.is_some() {
            target_id
        } else {
            self.db()
                .await?
                .query_opt(
                    "SELECT id FROM client_command_log
                     WHERE client_id=$1 AND finished_at IS NULL AND delivered_at IS NOT NULL
                     ORDER BY delivered_at DESC, requested_at DESC, id DESC
                     LIMIT 1",
                    &[&client_id],
                )
                .await
                .map_err(|error| format!("fallback client command result: {error}"))?
                .map(|row| row.col::<String>(0))
                .transpose()?
        };
        let Some(target_id) = target_id else {
            return Ok(None);
        };
        self.db()
            .await?
            .execute(
                "UPDATE client_command_log SET finished_at=$2, ok=$3, result_json=$4 WHERE id=$1 AND client_id=$5 AND finished_at IS NULL",
                &[&target_id, &finished_at, &ok, &result_json, &client_id],
            )
            .await
            .map_err(|error| format!("store client command result: {error}"))?;
        Ok(Some(target_id))
    }

    pub async fn list_client_command_history(
        &self,
        client_id: &str,
        limit: i64,
    ) -> Result<Vec<ClientCommandLogRow>, String> {
        let limit = limit.clamp(1, MAX_CLIENT_COMMAND_HISTORY);
        let now = chrono::Utc::now().to_rfc3339();
        self.expire_stale_client_commands(client_id, &now).await?;
        self.db()
            .await?
            .query(
                "SELECT id, client_id, action, payload, requested_by, requested_at, expires_at, delivered_at, finished_at, ok, result_json
                 FROM client_command_log
                 WHERE client_id=$1
                 ORDER BY requested_at DESC, id DESC
                 LIMIT $2",
                &[&client_id, &limit],
            )
            .await
            .map_err(|error| format!("list client command history: {error}"))?
            .into_iter()
            .map(|row| client_command_log_from_row(&row))
            .collect()
    }

    pub async fn cancel_queued_client_command(
        &self,
        client_id: &str,
        command_id: &str,
        now: &str,
    ) -> Result<bool, String> {
        let updated = self
            .db()
            .await?
            .execute(
                "UPDATE client_command_log SET expires_at=$3 WHERE client_id=$1 AND id=$2 AND finished_at IS NULL AND delivered_at IS NULL AND expires_at::timestamptz > $4::text::timestamptz",
                &[&client_id, &command_id, &now, &now],
            )
            .await
            .map_err(|error| format!("cancel client command: {error}"))?;
        if updated == 0 {
            return Ok(false);
        }
        self.db()
            .await?
            .execute(
                "DELETE FROM client_commands WHERE client_id=$1 AND requested_at = (SELECT requested_at FROM client_command_log WHERE id=$2)",
                &[&client_id, &command_id],
            )
            .await
            .map_err(|error| format!("clear cancelled client command slot: {error}"))?;
        self.promote_next_client_command(client_id).await?;
        Ok(true)
    }

    pub async fn delete_client_command_if_requested_at(
        &self,
        client_id: &str,
        requested_at: &str,
    ) -> Result<usize, String> {
        let rows = self
            .db()
            .await?
            .execute(
                "DELETE FROM client_commands WHERE client_id=$1 AND requested_at=$2",
                &[&client_id, &requested_at],
            )
            .await
            .map(|rows| rows as usize)
            .map_err(|error| format!("delete client command: {error}"))?;
        if rows > 0 {
            let now = chrono::Utc::now().to_rfc3339();
            let _ = self
                .db()
                .await?
                .execute(
                    "UPDATE client_command_log SET expires_at=$3 WHERE client_id=$1 AND requested_at=$2 AND finished_at IS NULL",
                    &[&client_id, &requested_at, &now],
                )
                .await;
            self.promote_next_client_command(client_id).await?;
        }
        Ok(rows)
    }

    pub async fn ack_client_command(&self, client_id: &str) -> Result<usize, String> {
        let rows = self
            .db()
            .await?
            .execute("DELETE FROM client_commands WHERE client_id=$1", &[&client_id])
            .await
            .map(|rows| rows as usize)
            .map_err(|error| format!("ack client command: {error}"))?;
        self.promote_next_client_command(client_id).await?;
        Ok(rows)
    }

    pub async fn clear_client_command(&self, client_id: &str) -> Result<usize, String> {
        let slot = self.get_client_command(client_id).await?;
        let rows = self
            .db()
            .await?
            .execute("DELETE FROM client_commands WHERE client_id=$1", &[&client_id])
            .await
            .map(|rows| rows as usize)
            .map_err(|error| format!("clear client command: {error}"))?;
        if let Some((_, _, _, requested_at, _)) = slot {
            let now = chrono::Utc::now().to_rfc3339();
            let _ = self
                .db()
                .await?
                .execute(
                    "UPDATE client_command_log SET expires_at=$3 WHERE client_id=$1 AND requested_at=$2 AND finished_at IS NULL AND delivered_at IS NULL",
                    &[&client_id, &requested_at, &now],
                )
                .await;
        }
        self.promote_next_client_command(client_id).await?;
        Ok(rows)
    }

    pub async fn client_command_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_command_probe_{}", Uuid::new_v4());
        let client = ClientRegistration {
            id: id.clone(),
            name: "PostgreSQL command probe".into(),
            address: "127.0.0.1".into(),
            role: "player".into(),
            version: None,
            uptime_seconds: None,
            cpu_usage: None,
            cpu_temp: None,
            memory_used: None,
            memory_total: None,
            disk_used: None,
            disk_total: None,
            active_layout_id: None,
            last_seen: "1970-01-01T00:00:00Z".into(),
            last_command_result: None,
            last_command_at: None,
            installer_detected_max_displays: None,
            touch_binding: None,
            theme: None,
            max_displays: None,
            client_auth_token_hash: None,
        };
        self.register_client(&client, &[]).await?;
        let first_at = chrono::Utc::now().to_rfc3339();
        let second_at = (chrono::Utc::now() + chrono::Duration::seconds(1)).to_rfc3339();
        let third_at = (chrono::Utc::now() + chrono::Duration::seconds(2)).to_rfc3339();
        let fourth_at = (chrono::Utc::now() + chrono::Duration::seconds(3)).to_rfc3339();
        self.queue_client_command(&id, "restart", Some("{\"scope\":\"kiosk\"}"), &first_at, Some("probe"))
            .await?;
        let command = self.get_client_command(&id).await?.ok_or("queued command missing")?;
        if command.1 != "restart" || command.2.as_deref() != Some("{\"scope\":\"kiosk\"}") || command.4.as_deref() != Some("probe") {
            return Err("client command round-trip mismatch".into());
        }
        self.queue_client_command(&id, "audio_set_volume", None, &second_at, None).await?;
        let retained = self.get_client_command(&id).await?.ok_or("retained command missing")?;
        if retained.1 != "restart" || retained.2.as_deref() != Some("{\"scope\":\"kiosk\"}") {
            return Err("pending client command changed unexpectedly".into());
        }
        if self.delete_client_command_if_requested_at(&id, "wrong-time").await? != 0 {
            return Err("conditional command delete removed the wrong row".into());
        }
        if self.delete_client_command_if_requested_at(&id, &first_at).await? != 1 {
            return Err("conditional command delete affected the wrong number of rows".into());
        }
        let promoted = self.get_client_command(&id).await?.ok_or("queued follow-up command missing")?;
        if promoted.1 != "audio_set_volume" {
            return Err("follow-up client command was not promoted".into());
        }
        if self.clear_client_command(&id).await? != 1 {
            return Err("client command clear round-trip mismatch".into());
        }
        self.queue_client_command(&id, "restart", None, &third_at, None).await?;
        if self.clear_client_command(&id).await? != 1 || self.get_client_command(&id).await?.is_some() {
            return Err("client command clear round-trip mismatch".into());
        }
        self.queue_client_command(&id, "restart", None, &fourth_at, None).await?;
        if self.get_client_command(&id).await?.is_none() {
            return Err("client command missing before client deletion".into());
        }
        if !self.delete_client(&id).await? || self.client_exists(&id).await? {
            return Err("client deletion did not remove the client and queued command".into());
        }
        let remaining_commands: i64 = self.db().await?.query_one(
            "SELECT count(*) FROM client_commands WHERE client_id=$1", &[&id]
        ).await.map_err(|error| format!("check command cleanup: {error}"))?.col(0)?;
        let remaining_history: i64 = self.db().await?.query_one(
            "SELECT count(*) FROM client_command_log WHERE client_id=$1", &[&id]
        ).await.map_err(|error| format!("check command history cleanup: {error}"))?.col(0)?;
        let remaining_cooldowns: i64 = self.db().await?.query_one(
            "SELECT count(*) FROM client_command_cooldowns WHERE client_id=$1", &[&id]
        ).await.map_err(|error| format!("check cooldown cleanup: {error}"))?.col(0)?;
        if remaining_commands != 0 || remaining_history != 0 || remaining_cooldowns != 0 {
            return Err(format!("client command cleanup left {remaining_commands} commands, {remaining_history} history rows, and {remaining_cooldowns} cooldowns"));
        }
        Ok(())
    }

    pub async fn set_client_display_count(
        &self,
        client_id: &str,
        requested: Option<i64>,
    ) -> Result<Option<(i64, i64)>, String> {
        let installer = self
            .db().await?
            .query_opt(
                "SELECT COALESCE(installer_detected_max_displays, 1) FROM clients WHERE id=$1",
                &[&client_id],
            )
            .await
            .map_err(|error| format!("read client display limit: {error}"))?
            .map(|row| row.try_get::<_, i32>(0))
            .transpose()
            .map_err(|error| format!("read client display limit: {error}"))?;
        let Some(installer) = installer else {
            return Ok(None);
        };
        let installer = installer.clamp(1, 4);
        let requested_i32 = requested.map(|value| value.clamp(1, installer as i64) as i32);
        let active = requested_i32.unwrap_or(installer);
        self.db().await?
            .execute(
                "UPDATE clients SET max_displays=$1 WHERE id=$2",
                &[&requested_i32, &client_id],
            )
            .await
            .map_err(|error| format!("set client display count: {error}"))?;
        Ok(Some((installer as i64, active as i64)))
    }

    pub async fn client_exists(&self, client_id: &str) -> Result<bool, String> {
        self.db().await?
            .query_one("SELECT EXISTS(SELECT 1 FROM clients WHERE id=$1)", &[&client_id])
            .await
            .and_then(|row| row.try_get(0))
            .map_err(|error| format!("check client existence: {error}"))
    }

    pub async fn insert_diagnostics_bundle(
        &self,
        bundle_id: &str,
        client_id: &str,
        command_id: Option<&str>,
        filename: &str,
        size_bytes: i64,
        sha256: &str,
        created_at: &str,
        expires_at: &str,
        requested_by: Option<&str>,
    ) -> Result<(), String> {
        self.db()
            .await?
            .execute(
                "INSERT INTO client_diagnostics_bundles
                 (bundle_id, client_id, command_id, filename, size_bytes, sha256, created_at, expires_at, requested_by)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
                &[
                    &bundle_id,
                    &client_id,
                    &command_id,
                    &filename,
                    &size_bytes,
                    &sha256,
                    &created_at,
                    &expires_at,
                    &requested_by,
                ],
            )
            .await
            .map_err(|error| format!("insert diagnostics bundle: {error}"))?;
        Ok(())
    }

    pub async fn list_diagnostics_bundles(
        &self,
        client_id: &str,
        limit: i64,
    ) -> Result<Vec<ClientDiagnosticsBundleRow>, String> {
        let limit = limit.clamp(1, 200);
        self.db()
            .await?
            .query(
                "SELECT bundle_id, client_id, command_id, filename, size_bytes, sha256, created_at, expires_at, requested_by
                 FROM client_diagnostics_bundles
                 WHERE client_id=$1
                 ORDER BY created_at DESC, bundle_id DESC
                 LIMIT $2",
                &[&client_id, &limit],
            )
            .await
            .map_err(|error| format!("list diagnostics bundles: {error}"))?
            .into_iter()
            .map(|row| client_diagnostics_bundle_from_row(&row))
            .collect()
    }

    pub async fn get_diagnostics_bundle(
        &self,
        client_id: &str,
        bundle_id: &str,
    ) -> Result<Option<ClientDiagnosticsBundleRow>, String> {
        self.db()
            .await?
            .query_opt(
                "SELECT bundle_id, client_id, command_id, filename, size_bytes, sha256, created_at, expires_at, requested_by
                 FROM client_diagnostics_bundles
                 WHERE client_id=$1 AND bundle_id=$2",
                &[&client_id, &bundle_id],
            )
            .await
            .map_err(|error| format!("get diagnostics bundle: {error}"))?
            .map(|row| client_diagnostics_bundle_from_row(&row))
            .transpose()
    }

    pub async fn delete_diagnostics_bundle(
        &self,
        client_id: &str,
        bundle_id: &str,
    ) -> Result<bool, String> {
        let deleted = self
            .db()
            .await?
            .execute(
                "DELETE FROM client_diagnostics_bundles WHERE client_id=$1 AND bundle_id=$2",
                &[&client_id, &bundle_id],
            )
            .await
            .map_err(|error| format!("delete diagnostics bundle: {error}"))?;
        Ok(deleted > 0)
    }

    pub async fn list_expired_diagnostics_bundles(
        &self,
        client_id: &str,
        now: &str,
    ) -> Result<Vec<ClientDiagnosticsBundleRow>, String> {
        self.db()
            .await?
            .query(
                "SELECT bundle_id, client_id, command_id, filename, size_bytes, sha256, created_at, expires_at, requested_by
                 FROM client_diagnostics_bundles
                 WHERE client_id=$1 AND expires_at::timestamptz <= $2::text::timestamptz",
                &[&client_id, &now],
            )
            .await
            .map_err(|error| format!("list expired diagnostics bundles: {error}"))?
            .into_iter()
            .map(|row| client_diagnostics_bundle_from_row(&row))
            .collect()
    }

    pub async fn list_all_expired_diagnostics_bundles(
        &self,
        now: &str,
    ) -> Result<Vec<ClientDiagnosticsBundleRow>, String> {
        self.db()
            .await?
            .query(
                "SELECT bundle_id, client_id, command_id, filename, size_bytes, sha256, created_at, expires_at, requested_by
                 FROM client_diagnostics_bundles
                 WHERE expires_at::timestamptz <= $1::text::timestamptz",
                &[&now],
            )
            .await
            .map_err(|error| format!("list all expired diagnostics bundles: {error}"))?
            .into_iter()
            .map(|row| client_diagnostics_bundle_from_row(&row))
            .collect()
    }

    pub async fn list_overflow_diagnostics_bundles(
        &self,
        client_id: &str,
        keep: i64,
    ) -> Result<Vec<ClientDiagnosticsBundleRow>, String> {
        let keep = keep.max(1);
        self.db()
            .await?
            .query(
                "SELECT bundle_id, client_id, command_id, filename, size_bytes, sha256, created_at, expires_at, requested_by
                 FROM client_diagnostics_bundles
                 WHERE client_id=$1
                 ORDER BY created_at DESC, bundle_id DESC
                 OFFSET $2",
                &[&client_id, &keep],
            )
            .await
            .map_err(|error| format!("list overflow diagnostics bundles: {error}"))?
            .into_iter()
            .map(|row| client_diagnostics_bundle_from_row(&row))
            .collect()
    }

    pub async fn diagnostics_command_requester(
        &self,
        client_id: &str,
        command_id: &str,
    ) -> Result<Option<String>, String> {
        self.db()
            .await?
            .query_opt(
                "SELECT requested_by FROM client_command_log WHERE client_id=$1 AND id=$2",
                &[&client_id, &command_id],
            )
            .await
            .map_err(|error| format!("lookup diagnostics command requester: {error}"))?
            .map(|row| row.col(0))
            .transpose()
            .map(|value| value.flatten())
    }

    pub async fn get_client_auth_token_hash(&self, client_id: &str) -> Result<Option<String>, String> {
        self.db().await?
            .query_opt(
                "SELECT client_auth_token_hash FROM clients WHERE id=$1",
                &[&client_id],
            )
            .await
            .and_then(|row| row.map(|value| value.try_get::<_, Option<String>>(0)).transpose())
            .map(Option::flatten)
            .map_err(|error| format!("read client authentication state: {error}"))
    }

    pub async fn set_client_touch_binding(
        &self,
        client_id: &str,
        binding_json: &str,
    ) -> Result<bool, String> {
        self.db().await?
            .execute(
                "UPDATE clients SET touch_binding=$1 WHERE id=$2",
                &[&binding_json, &client_id],
            )
            .await
            .map(|rows| rows > 0)
            .map_err(|error| format!("set client touch binding: {error}"))
    }

    pub async fn client_controls_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_controls_probe_{}", Uuid::new_v4());
        let client = ClientRegistration {
            id: id.clone(),
            name: "PostgreSQL controls probe".into(),
            address: "127.0.0.1".into(),
            role: "player".into(),
            version: None,
            uptime_seconds: None,
            cpu_usage: None,
            cpu_temp: None,
            memory_used: None,
            memory_total: None,
            disk_used: None,
            disk_total: None,
            active_layout_id: None,
            last_seen: "1970-01-01T00:00:00Z".into(),
            last_command_result: None,
            last_command_at: None,
            installer_detected_max_displays: Some(3),
            touch_binding: None,
            theme: None,
            max_displays: None,
            client_auth_token_hash: None,
        };
        self.register_client(&client, &[]).await?;
        if !self.client_exists(&id).await? {
            return Err("registered client was not found".into());
        }
        if self.set_client_display_count(&id, Some(9)).await? != Some((3, 3)) {
            return Err("client display count was not clamped correctly".into());
        }
        if self.set_client_display_count(&id, None).await? != Some((3, 3)) {
            return Err("client display count default was not returned correctly".into());
        }
        if !self.set_client_touch_binding(&id, "{\"display\":0}").await? {
            return Err("client touch binding affected no rows".into());
        }
        let binding: Option<String> = self
            .db().await?
            .query_one("SELECT touch_binding FROM clients WHERE id=$1", &[&id])
            .await
            .map_err(|error| format!("read touch binding probe: {error}"))?
            .col(0)?;
        if binding.as_deref() != Some("{\"display\":0}") {
            return Err("client touch binding round-trip mismatch".into());
        }
        let deleted = self.db().await?.execute("DELETE FROM clients WHERE id=$1", &[&id]).await
            .map_err(|error| format!("clean controls probe: {error}"))?;
        if deleted != 1 {
            return Err(format!("expected one deleted controls probe row, got {deleted}"));
        }
        Ok(())
    }

    pub async fn get_display_state(&self) -> Result<DisplayState, String> {
        self.db().await?.query("SELECT display,layout_id FROM display_state ORDER BY display LIMIT 4096", &[]).await.and_then(|rows| Ok(DisplayState { assignments: rows.into_iter().map(|row| -> PgResult<_> { Ok(DisplayAssignment { display: row.try_get(0)?, layout_id: row.try_get(1)? }) }).collect::<PgResult<_>>()? })).map_err(|error| format!("get display state: {error}"))
    }

    pub async fn get_display_assignment(&self, display: &str) -> Result<Option<DisplayAssignment>, String> {
        self.db().await?.query_opt("SELECT display,layout_id FROM display_state WHERE display=$1", &[&display]).await.and_then(|row| row.map(|row| Ok(DisplayAssignment { display: row.try_get(0)?, layout_id: row.try_get(1)? })).transpose()).map_err(|error| format!("get display assignment: {error}"))
    }

    pub async fn set_display_assignment(&self, display: &str, layout_id: Option<&str>) -> Result<(), String> {
        self.db().await?.execute("INSERT INTO display_state (display,layout_id) VALUES ($1,$2) ON CONFLICT(display) DO UPDATE SET layout_id=EXCLUDED.layout_id", &[&display,&layout_id]).await.map(|_| ()).map_err(|error| format!("set display assignment: {error}"))
    }

    pub async fn delete_display_assignment(&self, display: &str) -> Result<usize, String> {
        self.db().await?.execute("DELETE FROM display_state WHERE display=$1", &[&display]).await.map(|count| count as usize).map_err(|error| format!("delete display assignment: {error}"))
    }

    pub async fn display_assignment_round_trip_probe(&self) -> Result<(), String> {
        let display = format!("__postgres_display_probe_{}", Uuid::new_v4());
        self.set_display_assignment(&display, Some("layout-probe")).await?;
        if self.get_display_assignment(&display).await?.ok_or("display assignment missing")?.layout_id != Some("layout-probe".into()) { return Err("display assignment mismatch".into()); }
        if self.get_display_state().await?.assignments.iter().all(|assignment| assignment.display != display) { return Err("display state listing mismatch".into()); }
        if self.delete_display_assignment(&display).await? != 1 { return Err("display assignment cleanup mismatch".into()); }
        Ok(())
    }
    fn user_from_row(row: &tokio_postgres::Row) -> PgResult<UserRecord> {
        Ok(UserRecord { id: row.try_get(0)?, username: row.try_get(1)?, display_name: row.try_get(2)?, role: row.try_get(3)?, active: row.try_get(4)?, created_at: row.try_get(5)?, updated_at: row.try_get(6)?, last_login_at: row.try_get(7)? })
    }

    pub async fn list_users(&self) -> Result<Vec<UserRecord>, String> {
        self.db().await?.query("SELECT id,username,display_name,role,active,created_at,updated_at,last_login_at FROM users ORDER BY active DESC,role,username LIMIT 10000", &[]).await.and_then(|rows| rows.iter().map(Self::user_from_row).collect()).map_err(|error| format!("list users: {error}"))
    }

    pub async fn get_user(&self, id: &str) -> Result<Option<UserRecord>, String> {
        self.db().await?.query_opt("SELECT id,username,display_name,role,active,created_at,updated_at,last_login_at FROM users WHERE id=$1", &[&id]).await.and_then(|row| row.as_ref().map(Self::user_from_row).transpose()).map_err(|error| format!("get user: {error}"))
    }

    pub async fn count_active_admins(&self) -> Result<i64, String> {
        self.db().await?.query_one("SELECT count(*) FROM users WHERE role='admin' AND active=true", &[]).await.and_then(|row| row.try_get(0)).map_err(|error| format!("count active admins: {error}"))
    }

    pub async fn create_user(&self, id: &str, username: &str, display_name: &str, role: &str, password_hash: &str, active: bool, now: &str) -> Result<(), String> {
        self.db().await?.execute("INSERT INTO users (id,username,display_name,role,password_hash,active,created_at,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$7)", &[&id,&username,&display_name,&role,&password_hash,&active,&now]).await.map(|_| ()).map_err(|error| format!("create user: {error}"))
    }

    pub async fn create_initial_admin(
        &self,
        id: &str,
        username: &str,
        display_name: &str,
        password_hash: &str,
        now: &str,
    ) -> Result<bool, String> {
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client
            .transaction()
            .await
            .map_err(|error| format!("begin initial admin transaction: {error}"))?;
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended('screentra.initial_admin', 0))",
                &[],
            )
            .await
            .map_err(|error| format!("lock initial admin setup: {error}"))?;
        let existing: i64 = transaction
            .query_one(
                "SELECT count(*) FROM users WHERE role='admin' AND active=true",
                &[],
            )
            .await
            .map_err(|error| format!("count active admins: {error}"))?
            .col(0)?;
        if existing > 0 {
            return Ok(false);
        }
        transaction
            .execute(
                "INSERT INTO users (id,username,display_name,role,password_hash,active,created_at,updated_at) VALUES ($1,$2,$3,'admin',$4,true,$5,$5)",
                &[&id, &username, &display_name, &password_hash, &now],
            )
            .await
            .map_err(|error| format!("create initial admin: {error}"))?;
        transaction
            .commit()
            .await
            .map_err(|error| format!("commit initial admin: {error}"))?;
        Ok(true)
    }

    pub async fn update_user(&self, id: &str, username: &str, display_name: &str, role: &str, password_hash: Option<&str>, active: bool, now: &str) -> Result<bool, String> {
        let changed = match password_hash { Some(hash) => self.db().await?.execute("UPDATE users SET username=$1,display_name=$2,role=$3,password_hash=$4,active=$5,updated_at=$6 WHERE id=$7", &[&username,&display_name,&role,&hash,&active,&now,&id]).await, None => self.db().await?.execute("UPDATE users SET username=$1,display_name=$2,role=$3,active=$4,updated_at=$5 WHERE id=$6", &[&username,&display_name,&role,&active,&now,&id]).await }.map_err(|error| format!("update user: {error}"))?;
        Ok(changed > 0)
    }

    pub async fn delete_user_record(&self, id: &str) -> Result<bool, String> {
        self.db().await?.execute("DELETE FROM users WHERE id=$1", &[&id]).await.map(|count| count > 0).map_err(|error| format!("delete user: {error}"))
    }

    pub async fn list_user_scopes(&self, username: &str) -> Result<Vec<crate::scope::UserScope>, String> {
        self.db()
            .await?
            .query(
                "SELECT scope_type, scope_value FROM user_scopes WHERE username=$1 ORDER BY scope_type, scope_value",
                &[&username],
            )
            .await
            .map_err(|error| format!("list user scopes: {error}"))?
            .into_iter()
            .map(|row| {
                Ok(crate::scope::UserScope {
                    scope_type: row.try_get(0).map_err(|error| format!("list user scopes: {error}"))?,
                    value: row.try_get(1).map_err(|error| format!("list user scopes: {error}"))?,
                })
            })
            .collect()
    }

    pub async fn list_all_user_scopes(&self) -> Result<Vec<(String, crate::scope::UserScope)>, String> {
        self.db()
            .await?
            .query(
                "SELECT username, scope_type, scope_value FROM user_scopes ORDER BY username, scope_type, scope_value LIMIT 100000",
                &[],
            )
            .await
            .map_err(|error| format!("list all user scopes: {error}"))?
            .into_iter()
            .map(|row| {
                Ok((
                    row.try_get(0).map_err(|error| format!("list all user scopes: {error}"))?,
                    crate::scope::UserScope {
                        scope_type: row.try_get(1).map_err(|error| format!("list all user scopes: {error}"))?,
                        value: row.try_get(2).map_err(|error| format!("list all user scopes: {error}"))?,
                    },
                ))
            })
            .collect()
    }

    pub async fn replace_user_scopes(
        &self,
        username: &str,
        scopes: &[crate::scope::UserScope],
    ) -> Result<(), String> {
        let mut client = self.db().await?;
        let tx = client
            .transaction()
            .await
            .map_err(|error| format!("replace user scopes: {error}"))?;
        tx.execute("DELETE FROM user_scopes WHERE username=$1", &[&username])
            .await
            .map_err(|error| format!("replace user scopes: {error}"))?;
        for scope in scopes {
            tx.execute(
                "INSERT INTO user_scopes (username, scope_type, scope_value) VALUES ($1,$2,$3)",
                &[&username, &scope.scope_type, &scope.value],
            )
            .await
            .map_err(|error| format!("replace user scopes: {error}"))?;
        }
        tx.commit()
            .await
            .map_err(|error| format!("replace user scopes: {error}"))
    }

    pub async fn get_layout_created_by(&self, layout_id: &str) -> Result<Option<String>, String> {
        self.db()
            .await?
            .query_opt("SELECT created_by FROM layouts WHERE id=$1", &[&layout_id])
            .await
            .map_err(|error| format!("get layout created_by: {error}"))?
            .map(|row| row.try_get(0).map_err(|error| format!("get layout created_by: {error}")))
            .transpose()
            .map(|value| value.flatten())
    }

    pub async fn set_layout_created_by_if_empty(&self, layout_id: &str, username: &str) -> Result<(), String> {
        self.db()
            .await?
            .execute(
                "UPDATE layouts SET created_by=$1 WHERE id=$2 AND (created_by IS NULL OR created_by='')",
                &[&username, &layout_id],
            )
            .await
            .map(|_| ())
            .map_err(|error| format!("set layout created_by: {error}"))
    }

    pub async fn list_layout_ids_created_by(&self, username: &str) -> Result<HashSet<String>, String> {
        let rows = self
            .db()
            .await?
            .query("SELECT id FROM layouts WHERE created_by=$1 LIMIT 10000", &[&username])
            .await
            .map_err(|error| format!("list layouts created_by: {error}"))?;
        let mut ids = HashSet::new();
        for row in rows {
            ids.insert(row.try_get(0).map_err(|error| format!("list layouts created_by: {error}"))?);
        }
        Ok(ids)
    }

    pub async fn list_display_assigned_layouts(&self) -> Result<Vec<(String, String)>, String> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT client_id, assigned_layout_id FROM client_displays WHERE assigned_layout_id IS NOT NULL AND assigned_layout_id <> '' LIMIT 20000",
                &[],
            )
            .await
            .map_err(|error| format!("list display assigned layouts: {error}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push((
                row.try_get(0).map_err(|error| format!("list display assigned layouts: {error}"))?,
                row.try_get(1).map_err(|error| format!("list display assigned layouts: {error}"))?,
            ));
        }
        Ok(out)
    }

    pub async fn any_layout_approval_required(&self) -> Result<bool, String> {
        let required: bool = self
            .db()
            .await?
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM layout_approval_settings WHERE require_approval)",
                &[],
            )
            .await
            .map_err(|error| format!("check layout approval settings: {error}"))?
            .try_get(0)
            .map_err(|error| format!("check layout approval settings: {error}"))?;
        Ok(required)
    }

    pub async fn list_pending_layout_approval_layout_ids(&self) -> Result<Vec<String>, String> {
        self.db()
            .await?
            .query(
                "SELECT DISTINCT layout_id FROM layout_approval_requests WHERE status='pending'",
                &[],
            )
            .await
            .map_err(|error| format!("list pending layout approvals: {error}"))?
            .into_iter()
            .map(|row| {
                row.try_get(0)
                    .map_err(|error| format!("list pending layout approvals: {error}"))
            })
            .collect()
    }

    pub async fn list_layout_approval_settings(
        &self,
    ) -> Result<Vec<crate::layout_approvals::ApprovalSetting>, String> {
        self.db()
            .await?
            .query(
                "SELECT scope_type, scope_value, require_approval FROM layout_approval_settings ORDER BY scope_type, scope_value",
                &[],
            )
            .await
            .map_err(|error| format!("list layout approval settings: {error}"))?
            .into_iter()
            .map(|row| {
                Ok(crate::layout_approvals::ApprovalSetting {
                    scope_type: row.try_get(0).map_err(|error| format!("list layout approval settings: {error}"))?,
                    scope_value: row.try_get(1).map_err(|error| format!("list layout approval settings: {error}"))?,
                    require_approval: row.try_get(2).map_err(|error| format!("list layout approval settings: {error}"))?,
                })
            })
            .collect()
    }

    pub async fn replace_layout_approval_settings(
        &self,
        settings: &[crate::layout_approvals::ApprovalSetting],
    ) -> Result<(), String> {
        let mut client = self.db().await?;
        let tx = client
            .transaction()
            .await
            .map_err(|error| format!("replace layout approval settings: {error}"))?;
        tx.execute("DELETE FROM layout_approval_settings", &[])
            .await
            .map_err(|error| format!("replace layout approval settings: {error}"))?;
        for setting in settings {
            tx.execute(
                "INSERT INTO layout_approval_settings (scope_type, scope_value, require_approval) VALUES ($1,$2,$3)",
                &[&setting.scope_type, &setting.scope_value, &setting.require_approval],
            )
            .await
            .map_err(|error| format!("replace layout approval settings: {error}"))?;
        }
        tx.commit()
            .await
            .map_err(|error| format!("replace layout approval settings: {error}"))
    }

    fn approval_request_from_row(
        row: &tokio_postgres::Row,
    ) -> Result<crate::layout_approvals::ApprovalRequest, String> {
        Ok(crate::layout_approvals::ApprovalRequest {
            id: row.try_get(0).map_err(|error| format!("read approval request: {error}"))?,
            layout_id: row.try_get(1).map_err(|error| format!("read approval request: {error}"))?,
            revision_snapshot: row.try_get(2).map_err(|error| format!("read approval request: {error}"))?,
            note: row.try_get(3).map_err(|error| format!("read approval request: {error}"))?,
            submitted_by: row.try_get(4).map_err(|error| format!("read approval request: {error}"))?,
            submitted_at: row.try_get(5).map_err(|error| format!("read approval request: {error}"))?,
            status: row.try_get(6).map_err(|error| format!("read approval request: {error}"))?,
            decided_by: row.try_get(7).map_err(|error| format!("read approval request: {error}"))?,
            decided_at: row.try_get(8).map_err(|error| format!("read approval request: {error}"))?,
            comment: row.try_get(9).map_err(|error| format!("read approval request: {error}"))?,
            published_revision_id: row.try_get(10).map_err(|error| format!("read approval request: {error}"))?,
        })
    }

    pub async fn insert_layout_approval_request(
        &self,
        request: &crate::layout_approvals::ApprovalRequest,
    ) -> Result<(), String> {
        self.db()
            .await?
            .execute(
                "INSERT INTO layout_approval_requests (id, layout_id, revision_snapshot, note, submitted_by, submitted_at, status, decided_by, decided_at, comment, published_revision_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
                &[
                    &request.id,
                    &request.layout_id,
                    &request.revision_snapshot,
                    &request.note,
                    &request.submitted_by,
                    &request.submitted_at,
                    &request.status,
                    &request.decided_by,
                    &request.decided_at,
                    &request.comment,
                    &request.published_revision_id,
                ],
            )
            .await
            .map(|_| ())
            .map_err(|error| format!("insert layout approval request: {error}"))
    }

    pub async fn get_layout_approval_request(
        &self,
        id: &str,
    ) -> Result<Option<crate::layout_approvals::ApprovalRequest>, String> {
        let row = self
            .db()
            .await?
            .query_opt(
                "SELECT id, layout_id, revision_snapshot, note, submitted_by, submitted_at, status, decided_by, decided_at, comment, published_revision_id FROM layout_approval_requests WHERE id=$1",
                &[&id],
            )
            .await
            .map_err(|error| format!("get layout approval request: {error}"))?;
        row.map(|row| Self::approval_request_from_row(&row)).transpose()
    }

    pub async fn list_layout_approval_requests(
        &self,
        status: Option<&str>,
    ) -> Result<Vec<crate::layout_approvals::ApprovalRequest>, String> {
        let rows = if let Some(status) = status {
            self.db()
                .await?
                .query(
                    "SELECT id, layout_id, revision_snapshot, note, submitted_by, submitted_at, status, decided_by, decided_at, comment, published_revision_id FROM layout_approval_requests WHERE status=$1 ORDER BY submitted_at DESC LIMIT 1000",
                    &[&status],
                )
                .await
        } else {
            self.db()
                .await?
                .query(
                    "SELECT id, layout_id, revision_snapshot, note, submitted_by, submitted_at, status, decided_by, decided_at, comment, published_revision_id FROM layout_approval_requests ORDER BY submitted_at DESC LIMIT 1000",
                    &[],
                )
                .await
        }
        .map_err(|error| format!("list layout approval requests: {error}"))?;
        rows.iter()
            .map(Self::approval_request_from_row)
            .collect()
    }

    pub async fn supersede_pending_layout_approvals(
        &self,
        layout_id: &str,
        decided_by: &str,
        decided_at: &str,
    ) -> Result<i64, String> {
        self.db()
            .await?
            .execute(
                "UPDATE layout_approval_requests SET status='superseded', decided_by=$1, decided_at=$2 WHERE layout_id=$3 AND status='pending'",
                &[&decided_by, &decided_at, &layout_id],
            )
            .await
            .map(|count| count as i64)
            .map_err(|error| format!("supersede layout approval requests: {error}"))
    }

    pub async fn decide_layout_approval_request(
        &self,
        id: &str,
        status: &str,
        decided_by: &str,
        decided_at: &str,
        comment: Option<&str>,
        published_revision_id: Option<i64>,
    ) -> Result<(), String> {
        let updated = self
            .db()
            .await?
            .execute(
                "UPDATE layout_approval_requests SET status=$1, decided_by=$2, decided_at=$3, comment=$4, published_revision_id=$5 WHERE id=$6 AND status='pending'",
                &[&status, &decided_by, &decided_at, &comment, &published_revision_id, &id],
            )
            .await
            .map_err(|error| format!("decide layout approval request: {error}"))?;
        if updated == 0 {
            return Err("Approval request is no longer pending".into());
        }
        Ok(())
    }

    pub async fn list_layout_assignment_targets(
        &self,
        layout_id: &str,
    ) -> Result<Vec<(String, Option<String>, Option<String>)>, String> {
        let rows = self
            .db()
            .await?
            .query(
                "SELECT DISTINCT c.id, c.site, c.building
                 FROM clients c
                 WHERE c.assigned_layout_id=$1 OR c.active_layout_id=$1
                 UNION
                 SELECT DISTINCT c.id, c.site, c.building
                 FROM client_displays d
                 JOIN clients c ON c.id = d.client_id
                 WHERE d.assigned_layout_id=$1",
                &[&layout_id],
            )
            .await
            .map_err(|error| format!("list layout assignment targets: {error}"))?;
        rows.into_iter()
            .map(|row| {
                Ok((
                    row.try_get(0).map_err(|error| format!("list layout assignment targets: {error}"))?,
                    row.try_get(1).map_err(|error| format!("list layout assignment targets: {error}"))?,
                    row.try_get(2).map_err(|error| format!("list layout assignment targets: {error}"))?,
                ))
            })
            .collect()
    }

    pub async fn set_layout_publish_window(
        &self,
        layout_id: &str,
        publish_at: Option<&str>,
        expires_at: Option<&str>,
    ) -> Result<(), String> {
        self.db()
            .await?
            .execute(
                "UPDATE layouts SET publish_at=$1, expires_at=$2 WHERE id=$3",
                &[&publish_at, &expires_at, &layout_id],
            )
            .await
            .map(|_| ())
            .map_err(|error| format!("set layout publish window: {error}"))
    }

    pub async fn list_scope_catalog(&self) -> Result<(Vec<String>, Vec<String>, Vec<String>, Vec<(String, String)>), String> {
        let db = self.db().await?;
        let sites = db
            .query("SELECT DISTINCT site FROM clients WHERE site IS NOT NULL AND site <> '' ORDER BY site LIMIT 10000", &[])
            .await
            .map_err(|error| format!("list scope sites: {error}"))?
            .into_iter()
            .map(|row| row.try_get(0).map_err(|error| format!("list scope sites: {error}")))
            .collect::<Result<Vec<String>, _>>()?;
        let buildings = db
            .query("SELECT DISTINCT building FROM clients WHERE building IS NOT NULL AND building <> '' ORDER BY building LIMIT 10000", &[])
            .await
            .map_err(|error| format!("list scope buildings: {error}"))?
            .into_iter()
            .map(|row| row.try_get(0).map_err(|error| format!("list scope buildings: {error}")))
            .collect::<Result<Vec<String>, _>>()?;
        let clients = db
            .query("SELECT id FROM clients ORDER BY id LIMIT 10000", &[])
            .await
            .map_err(|error| format!("list scope clients: {error}"))?
            .into_iter()
            .map(|row| row.try_get(0).map_err(|error| format!("list scope clients: {error}")))
            .collect::<Result<Vec<String>, _>>()?;
        let folders = db
            .query("SELECT id, name FROM layout_folders ORDER BY name, id LIMIT 10000", &[])
            .await
            .map_err(|error| format!("list scope folders: {error}"))?
            .into_iter()
            .map(|row| {
                Ok((
                    row.try_get(0).map_err(|error| format!("list scope folders: {error}"))?,
                    row.try_get(1).map_err(|error| format!("list scope folders: {error}"))?,
                ))
            })
            .collect::<Result<Vec<(String, String)>, String>>()?;
        Ok((sites, buildings, clients, folders))
    }

    pub async fn user_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_user_probe_{}", Uuid::new_v4());
        self.create_user(&id,"probe-admin","Probe Admin","admin","hash-1",true,"2026-01-01T00:00:00Z").await?;
        if self.get_user(&id).await?.ok_or("user missing")?.username != "probe-admin" { return Err("user round-trip mismatch".into()); }
        if self.count_active_admins().await? != 1 { return Err("active admin count mismatch".into()); }
        if !self.update_user(&id,"probe-admin-2","Probe Admin 2","admin",None,false,"2026-01-02T00:00:00Z").await? { return Err("user update failed".into()); }
        if self.get_user(&id).await?.ok_or("updated user missing")?.active { return Err("user active flag mismatch".into()); }
        if !self.delete_user_record(&id).await? || self.get_user(&id).await?.is_some() { return Err("user cleanup failed".into()); }
        Ok(())
    }
    /// `--postgres-table-smoke`: the interactive data tables exist and a
    /// round trip through the shared data primitives works.
    pub async fn table_admin_round_trip_probe(&self) -> Result<(), String> {
        for table in ["data_tables", "data_fields", "data_table_versions", "data_records", "data_unique_keys", "layout_data_bindings", "data_audit"] {
            let rows = self.db().await?.query("SELECT 1 FROM information_schema.tables WHERE table_schema='public' AND table_name=$1", &[&table]).await.map_err(|error| format!("table probe: {error}"))?;
            if rows.is_empty() { return Err(format!("{table} table missing")); }
        }
        let rows = self.data_query("SELECT COUNT(*) FROM data_tables WHERE id = ?1", &[crate::interactive_data::DVal::Text(Some("probe-missing".into()))]).await?;
        if rows.len() != 1 { return Err("data primitive round trip failed".into()); }
        Ok(())
    }

    pub async fn vacuum(&self) -> Result<(), String> {
        self.db().await?
            .batch_execute("VACUUM")
            .await
            .map_err(|error| format!("vacuum: {error}"))
    }

    pub async fn maintenance_round_trip_probe(&self) -> Result<(), String> {
        self.vacuum().await
    }

    pub async fn get_refresh_epoch(&self) -> Result<i64, String> {
        self.db().await?.query_one("SELECT epoch FROM refresh_state WHERE id=1", &[]).await.and_then(|row| row.try_get(0)).map_err(|error| format!("get refresh epoch: {error}"))
    }

    pub async fn bump_refresh_epoch(&self) -> Result<i64, String> {
        self.db().await?.execute("UPDATE refresh_state SET epoch=epoch+1 WHERE id=1", &[]).await.map_err(|error| format!("bump refresh epoch: {error}"))?;
        self.get_refresh_epoch().await
    }

    pub async fn refresh_epoch_round_trip_probe(&self) -> Result<(), String> {
        let before = self.get_refresh_epoch().await?;
        let after = self.bump_refresh_epoch().await?;
        if after != before + 1 { return Err(format!("refresh epoch did not increment: before={before}, after={after}")); }
        Ok(())
    }
    async fn interactive_submission_rows(&self, id: Option<i64>) -> Result<Vec<serde_json::Value>, String> {
        let sql = "SELECT id,client_id,client_address,interactive_layout_id,interactive_layout_name,widget_id,widget_type,widget_label,payload_json,collected_at,received_at,google_sync_status,google_sync_message,google_synced_at,google_sheet_id FROM interactive_submissions";
        let rows = match id {
            Some(id) => self.db().await?.query(&format!("{sql} WHERE id=$1 LIMIT 1"), &[&id]).await,
            None => self.db().await?.query(&format!("{sql} ORDER BY id DESC LIMIT 10000"), &[]).await,
        }
        .map_err(|error| format!("list interactive submissions: {error}"))?;
        rows.into_iter().map(|row| -> Result<_, String> { Ok(serde_json::json!({"id": row.col::<i64>(0)?, "client_id": row.col::<String>(1)?, "client_address": row.col::<Option<String>>(2)?, "interactive_layout_id": row.col::<Option<String>>(3)?, "interactive_layout_name": row.col::<Option<String>>(4)?, "widget_id": row.col::<String>(5)?, "widget_type": row.col::<String>(6)?, "widget_label": row.col::<Option<String>>(7)?, "payload_json": row.col::<String>(8)?, "collected_at": row.col::<String>(9)?, "received_at": row.col::<String>(10)?, "google_sync_status": row.col::<String>(11)?, "google_sync_message": row.col::<Option<String>>(12)?, "google_synced_at": row.col::<Option<String>>(13)?, "google_sheet_id": row.col::<Option<String>>(14)?})) }).collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn insert_interactive_submission(&self, client_id: &str, client_address: Option<&str>, interactive_layout_id: Option<&str>, interactive_layout_name: Option<&str>, widget_id: &str, widget_type: &str, widget_label: Option<&str>, payload_json: &str, collected_at: &str) -> Result<i64, String> {
        let row = self.db().await?.query_one("INSERT INTO interactive_submissions (client_id,client_address,interactive_layout_id,interactive_layout_name,widget_id,widget_type,widget_label,payload_json,collected_at,received_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING id", &[&client_id, &client_address, &interactive_layout_id, &interactive_layout_name, &widget_id, &widget_type, &widget_label, &payload_json, &collected_at, &chrono::Utc::now().to_rfc3339()]).await.map_err(|error| format!("insert interactive submission: {error}"))?;
        row.col(0)
    }

    pub async fn list_interactive_submissions(&self, limit: i64, client_filter: Option<&str>, page_filter: Option<&str>, status_filter: Option<&str>) -> Result<Vec<serde_json::Value>, String> {
        let limit = limit.clamp(0, 10_000);
        let rows = self.db().await?.query(
            "SELECT id,client_id,client_address,interactive_layout_id,interactive_layout_name,widget_id,widget_type,widget_label,payload_json,collected_at,received_at,google_sync_status,google_sync_message,google_synced_at,google_sheet_id FROM interactive_submissions WHERE ($1::text IS NULL OR client_id=$1) AND ($2::text IS NULL OR interactive_layout_id=$2) AND ($3::text IS NULL OR google_sync_status=$3) ORDER BY id DESC LIMIT $4",
            &[&client_filter, &page_filter, &status_filter, &limit],
        ).await.map_err(|error| format!("list interactive submissions: {error}"))?;
        rows.into_iter().map(|row| -> Result<_, String> { Ok(serde_json::json!({"id": row.col::<i64>(0)?, "client_id": row.col::<String>(1)?, "client_address": row.col::<Option<String>>(2)?, "interactive_layout_id": row.col::<Option<String>>(3)?, "interactive_layout_name": row.col::<Option<String>>(4)?, "widget_id": row.col::<String>(5)?, "widget_type": row.col::<String>(6)?, "widget_label": row.col::<Option<String>>(7)?, "payload_json": row.col::<String>(8)?, "collected_at": row.col::<String>(9)?, "received_at": row.col::<String>(10)?, "google_sync_status": row.col::<String>(11)?, "google_sync_message": row.col::<Option<String>>(12)?, "google_synced_at": row.col::<Option<String>>(13)?, "google_sheet_id": row.col::<Option<String>>(14)?})) }).collect()
    }

    pub async fn get_interactive_submission(&self, id: i64) -> Result<Option<serde_json::Value>, String> {
        Ok(self.interactive_submission_rows(Some(id)).await?.into_iter().next())
    }

    pub async fn update_interactive_submission_sync_status(&self, ids: &[i64], status: &str, message: Option<&str>, sheet_id: Option<&str>) -> Result<usize, String> {
        if ids.len() > 10_000 {
            return Err("too many interactive submission ids".to_string());
        }
        let mut updated = 0;
        for id in ids { updated += self.db().await?.execute("UPDATE interactive_submissions SET google_sync_status=$1,google_sync_message=$2,google_synced_at=$3,google_sheet_id=$4 WHERE id=$5", &[&status, &message, &chrono::Utc::now().to_rfc3339(), &sheet_id, &id]).await.map_err(|error| format!("update submission sync status: {error}"))? as usize; }
        Ok(updated)
    }

    pub async fn count_interactive_submissions(&self, status_filter: Option<&str>) -> Result<i64, String> {
        self.db().await?.query_one("SELECT count(*) FROM interactive_submissions WHERE ($1::text IS NULL OR google_sync_status=$1)", &[&status_filter]).await.and_then(|row| row.try_get(0)).map_err(|error| format!("count interactive submissions: {error}"))
    }

    pub async fn delete_interactive_submissions(&self, ids: &[i64]) -> Result<usize, String> {
        if ids.len() > 10_000 {
            return Err("too many interactive submission ids".to_string());
        }
        let mut deleted = 0; for id in ids { deleted += self.db().await?.execute("DELETE FROM interactive_submissions WHERE id=$1", &[&id]).await.map_err(|error| format!("delete interactive submission: {error}"))? as usize; } Ok(deleted)
    }

    pub async fn interactive_submission_round_trip_probe(&self) -> Result<(), String> {
        let client_id = format!("__postgres_submission_probe_{}", Uuid::new_v4());
        let id = self.insert_interactive_submission(&client_id, Some("127.0.0.1"), Some("interactive-page"), Some("Probe page"), "button-1", "button", Some("Submit"), "{\"value\":true}", "2026-01-01T00:00:00Z").await?;
        if self.get_interactive_submission(id).await?.ok_or("submission missing")?["client_id"] != client_id { return Err("submission round-trip mismatch".into()); }
        if self.count_interactive_submissions(Some("pending")).await? != 1 { return Err("submission count mismatch".into()); }
        self.update_interactive_submission_sync_status(&[id], "synced", Some("ok"), Some("sheet-1")).await?;
        if self.list_interactive_submissions(10, None, None, Some("synced")).await?.len() != 1 { return Err("submission status filter mismatch".into()); }
        if self.delete_interactive_submissions(&[id]).await? != 1 { return Err("submission delete mismatch".into()); }
        Ok(())
    }
    fn schedule_from_row(row: &tokio_postgres::Row) -> PgResult<ScheduleEntry> {
        let stored_windows: serde_json::Value = row.try_get(18)?;
        let day_windows: Vec<ScheduleDayWindow> = serde_json::from_value(stored_windows).unwrap_or_default();
        Ok(ScheduleEntry { id: row.try_get(0)?, display: row.try_get(1)?, layout_id: row.try_get::<_, Option<String>>(2)?.unwrap_or_default(), day_of_week: row.try_get(3)?, day_windows, start_time: row.try_get(4)?, end_time: row.try_get(5)?, created_at: row.try_get(6)?, layout_set_id: row.try_get(7)?, action: row.try_get(8)?, target_client: row.try_get(9)?, power_state: row.try_get(10)?, display_name: row.try_get(12)?, control_method: row.try_get(13)?, display_index: row.try_get::<_, Option<i32>>(14)?, brightness: row.try_get::<_, Option<i32>>(15)?, contrast: row.try_get::<_, Option<i32>>(16)?, end_action: row.try_get(17)? })
    }

    pub async fn list_schedules(&self) -> Result<Vec<ScheduleEntry>, String> {
        self.db().await?.query("SELECT id,display,layout_id,day_of_week,start_time,end_time,created_at,layout_set_id,action,target_client,power_state,updated_at,display_name,control_method,display_index,brightness,contrast,end_action,day_windows FROM schedules ORDER BY day_of_week,start_time LIMIT 10000", &[]).await.and_then(|rows| rows.iter().map(Self::schedule_from_row).collect()).map_err(|error| format!("list schedules: {error}"))
    }

    pub async fn get_schedule(&self, id: &str) -> Result<Option<ScheduleEntry>, String> {
        self.db().await?.query_opt("SELECT id,display,layout_id,day_of_week,start_time,end_time,created_at,layout_set_id,action,target_client,power_state,updated_at,display_name,control_method,display_index,brightness,contrast,end_action,day_windows FROM schedules WHERE id=$1", &[&id]).await.and_then(|row| row.as_ref().map(Self::schedule_from_row).transpose()).map_err(|error| format!("get schedule: {error}"))
    }

    pub async fn create_schedule(&self, entry: &ScheduleEntry) -> Result<(), String> {
        let index = entry.display_index.unwrap_or(0);
        let control_method = entry.control_method.as_deref().unwrap_or("auto");
        let layout_id = persisted_layout_id(&entry.layout_id);
        let day_windows = serde_json::to_value(&entry.day_windows).map_err(|error| format!("encode schedule day windows: {error}"))?;
        self.db().await?.execute("INSERT INTO schedules (id,display,layout_id,layout_set_id,day_of_week,start_time,end_time,created_at,action,target_client,power_state,display_name,control_method,display_index,brightness,contrast,end_action,day_windows) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)", &[&entry.id, &entry.display, &layout_id, &entry.layout_set_id, &entry.day_of_week, &entry.start_time, &entry.end_time, &entry.created_at, &entry.action, &entry.target_client, &entry.power_state, &entry.display_name, &control_method, &index, &entry.brightness, &entry.contrast, &entry.end_action, &day_windows]).await.map(|_| ()).map_err(|error| format!("create schedule: {error}"))?;
        self.db().await?.execute("DELETE FROM schedule_runtime_state WHERE schedule_id=$1", &[&entry.id]).await.map_err(|error| format!("reset schedule runtime state: {error}"))?;
        Ok(())
    }

    pub async fn update_schedule(&self, entry: &ScheduleEntry) -> Result<(), String> {
        let index = entry.display_index.unwrap_or(0);
        let control_method = entry.control_method.as_deref().unwrap_or("auto");
        let layout_id = persisted_layout_id(&entry.layout_id);
        let day_windows = serde_json::to_value(&entry.day_windows).map_err(|error| format!("encode schedule day windows: {error}"))?;
        if self.db().await?.execute("UPDATE schedules SET display=$2,layout_id=$3,layout_set_id=$4,day_of_week=$5,start_time=$6,end_time=$7,action=$8,target_client=$9,power_state=$10,display_name=$11,control_method=$12,display_index=$13,brightness=$14,contrast=$15,end_action=$16,day_windows=$17,updated_at=$18 WHERE id=$1", &[&entry.id, &entry.display, &layout_id, &entry.layout_set_id, &entry.day_of_week, &entry.start_time, &entry.end_time, &entry.action, &entry.target_client, &entry.power_state, &entry.display_name, &control_method, &index, &entry.brightness, &entry.contrast, &entry.end_action, &day_windows, &entry.created_at]).await.map_err(|error| format!("update schedule: {error}"))? == 0 { return Err("Schedule not found".into()); }
        self.db().await?.execute("DELETE FROM schedule_runtime_state WHERE schedule_id=$1", &[&entry.id]).await.map_err(|error| format!("reset schedule runtime state: {error}"))?;
        Ok(())
    }

    pub async fn delete_schedule(&self, id: &str) -> Result<(), String> {
        if self.db().await?.execute("DELETE FROM schedules WHERE id=$1", &[&id]).await.map_err(|error| format!("delete schedule: {error}"))? == 0 { return Err("Schedule not found".into()); }
        self.db().await?.execute("DELETE FROM schedule_runtime_state WHERE schedule_id=$1", &[&id]).await.map_err(|error| format!("delete schedule runtime state: {error}"))?;
        Ok(())
    }

    pub async fn get_schedule_runtime_active(&self, id: &str) -> Result<Option<bool>, String> {
        self.db().await?
            .query_opt("SELECT active FROM schedule_runtime_state WHERE schedule_id=$1", &[&id])
            .await
            .and_then(|row| row.map(|row| row.try_get(0)).transpose())
            .map_err(|error| format!("get schedule runtime state: {error}"))
    }

    pub async fn set_schedule_runtime_active(&self, id: &str, active: bool) -> Result<(), String> {
        self.db().await?
            .execute(
                "INSERT INTO schedule_runtime_state (schedule_id, active, updated_at) VALUES ($1,$2,$3) ON CONFLICT(schedule_id) DO UPDATE SET active=EXCLUDED.active, updated_at=EXCLUDED.updated_at",
                &[&id, &active, &chrono::Utc::now().to_rfc3339()],
            )
            .await
            .map(|_| ())
            .map_err(|error| format!("set schedule runtime state: {error}"))
    }

    pub async fn get_active_schedules_full(&self, current_time: &str, day_of_week: i32) -> Result<Vec<ScheduleEntry>, String> {
        if !(0..=6).contains(&day_of_week) {
            return Err("day_of_week must be between 0 and 6".into());
        }
        let schedules = self.db().await?
            .query(
                "SELECT id,display,layout_id,day_of_week,start_time,end_time,created_at,layout_set_id,action,target_client,power_state,updated_at,display_name,control_method,display_index,brightness,contrast,end_action,day_windows FROM schedules ORDER BY start_time,id",
                &[],
            )
            .await
            .and_then(|rows| rows.iter().map(Self::schedule_from_row).collect::<PgResult<Vec<_>>>())
            .map_err(|error| format!("get active schedules: {error}"))?;
        Ok(schedules.into_iter().filter(|schedule| schedule.is_active_at(current_time, day_of_week)).collect())
    }

    pub async fn log_schedule_run(&self, schedule_id: &str, action: &str, target: &str, success: bool, message: Option<&str>, occurred_at: &str) -> Result<i64, String> {
        self.db().await?.query_one("INSERT INTO schedule_runs (schedule_id,action,target,success,message,occurred_at) VALUES ($1,$2,$3,$4,$5,$6) RETURNING id", &[&schedule_id,&action,&target,&success,&message,&occurred_at]).await.and_then(|row| row.try_get(0)).map_err(|error| format!("log schedule run: {error}"))
    }
    pub async fn list_schedule_runs(&self, limit: i64) -> Result<Vec<ScheduleRun>, String> {
        let limit = limit.clamp(1, 500);
        self.db().await?.query("SELECT id,schedule_id,action,target,success,message,occurred_at FROM schedule_runs ORDER BY occurred_at DESC, id DESC LIMIT $1", &[&limit]).await.and_then(|rows| rows.into_iter().map(|row| -> PgResult<_> { Ok(ScheduleRun { id: row.try_get(0)?, schedule_id: row.try_get(1)?, action: row.try_get(2)?, target: row.try_get(3)?, success: row.try_get(4)?, message: row.try_get(5)?, occurred_at: row.try_get(6)? }) }).collect()).map_err(|error| format!("list schedule runs: {error}"))
    }
    pub async fn latest_schedule_run(&self, schedule_id: &str) -> Result<Option<ScheduleRun>, String> {
        self.db().await?
            .query_opt(
                "SELECT id,schedule_id,action,target,success,message,occurred_at FROM schedule_runs WHERE schedule_id=$1 ORDER BY occurred_at DESC, id DESC LIMIT 1",
                &[&schedule_id],
            )
            .await
            .and_then(|row| {
                row.map(|row| -> PgResult<_> {
                    Ok(ScheduleRun {
                        id: row.try_get(0)?,
                        schedule_id: row.try_get(1)?,
                        action: row.try_get(2)?,
                        target: row.try_get(3)?,
                        success: row.try_get(4)?,
                        message: row.try_get(5)?,
                        occurred_at: row.try_get(6)?,
                    })
                })
                .transpose()
            })
            .map_err(|error| format!("latest schedule run: {error}"))
    }
    pub async fn get_client_display_enabled(
        &self,
        client_id: &str,
        display_index: i64,
    ) -> Result<Option<bool>, String> {
        let display_index = display_index as i32;
        self.db().await?
            .query_opt(
                "SELECT enabled FROM client_displays WHERE client_id=$1 AND display_index=$2",
                &[&client_id, &display_index],
            )
            .await
            .map(|row| row.map(|row| row.get(0)))
            .map_err(|error| format!("get client display enabled: {error}"))
    }
    pub async fn record_audit_event(
        &self,
        actor: Option<&str>,
        role: Option<&str>,
        event_type: &str,
        target: Option<&str>,
        outcome: &str,
        detail: Option<&str>,
        occurred_at: &str,
    ) -> Result<i64, String> {
        fn bounded(value: &str, max: usize) -> String {
            value
                .chars()
                .filter(|c| !c.is_control())
                .take(max)
                .collect()
        }
        let actor = actor.map(|value| bounded(value, 128));
        let role = role.map(|value| bounded(value, 64));
        let event_type = bounded(event_type, 96);
        let target = target.map(|value| bounded(value, 256));
        let outcome = bounded(outcome, 32);
        let detail = detail.map(|value| bounded(value, 512));
        let occurred_at = bounded(occurred_at, 64);
        self.db().await?
            .query_one(
                "INSERT INTO audit_events (actor,role,event_type,target,outcome,detail,occurred_at) VALUES ($1,$2,$3,$4,$5,$6,$7) RETURNING id",
                &[&actor, &role, &event_type, &target, &outcome, &detail, &occurred_at],
            )
            .await
            .and_then(|row| row.try_get(0))
            .map_err(|error| format!("record audit event: {error}"))
    }

    pub async fn list_audit_events(&self, limit: i64) -> Result<Vec<AuditEvent>, String> {
        let limit = limit.clamp(1, 500);
        self.db().await?
            .query(
                "SELECT id,actor,role,event_type,target,outcome,detail,occurred_at FROM audit_events ORDER BY id DESC LIMIT $1",
                &[&limit],
            )
            .await
            .and_then(|rows| {
                rows.into_iter()
                    .map(|row| -> PgResult<_> {
                        Ok(AuditEvent {
                            id: row.try_get(0)?,
                            actor: row.try_get(1)?,
                            role: row.try_get(2)?,
                            event_type: row.try_get(3)?,
                            target: row.try_get(4)?,
                            outcome: row.try_get(5)?,
                            detail: row.try_get(6)?,
                            occurred_at: row.try_get(7)?,
                        })
                    })
                    .collect()
            })
            .map_err(|error| format!("list audit events: {error}"))
    }
    pub async fn schedule_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_schedule_probe_{}", Uuid::new_v4());
        let layout_id = format!("__postgres_schedule_layout_{}", Uuid::new_v4());
        self.db().await?.execute("INSERT INTO layouts (id,name,created_at,updated_at) VALUES ($1,$2,$3,$4)", &[&layout_id, &"Schedule probe layout", &"2026-01-01T00:00:00Z", &"2026-01-01T00:00:00Z"]).await.map_err(|error| format!("create schedule probe layout: {error}"))?;
        let entry = ScheduleEntry { id: id.clone(), display: "HDMI-A-1".into(), layout_id: layout_id.clone(), layout_set_id: None, day_of_week: -1, day_windows: Vec::new(), start_time: "08:00".into(), end_time: "17:00".into(), created_at: "2026-01-01T00:00:00Z".into(), action: "switch_layout".into(), target_client: None, power_state: None, display_name: Some("Probe schedule".into()), control_method: None, display_index: None, brightness: None, contrast: None, end_action: "none".into() };
        self.create_schedule(&entry).await?;
        let stored = self.get_schedule(&id).await?.ok_or("schedule missing")?;
        if stored.display != entry.display || stored.day_of_week != -1 || stored.display_name != Some("Probe schedule".into()) || stored.control_method != Some("auto".into()) || stored.display_index != Some(0) { return Err("schedule round-trip mismatch".into()); }
        let active = self.get_active_schedules_full("10:00", 1).await?;
        if !active.iter().any(|item| item.id == id) { return Err("active schedule lookup mismatch".into()); }
        if self.get_active_schedules_full("19:00", 1).await?.iter().any(|item| item.id == id) { return Err("inactive schedule was returned".into()); }
        let mut updated = stored; updated.end_time = "18:00".into(); self.update_schedule(&updated).await?;
        if self.get_schedule(&id).await?.ok_or("updated schedule missing")?.end_time != "18:00" { return Err("schedule update mismatch".into()); }
        let run_id = self.log_schedule_run(&id, "switch_layout", "HDMI-A-1", true, Some("ok"), "2026-01-01T08:00:00Z").await?;
        if self.list_schedule_runs(0).await?.is_empty() { return Err("schedule run listing mismatch".into()); }
        self.db().await?.execute("DELETE FROM schedule_runs WHERE id=$1", &[&run_id]).await.map_err(|error| format!("clean schedule run: {error}"))?;
        self.delete_schedule(&id).await?;
        self.db().await?.execute("DELETE FROM layouts WHERE id=$1", &[&layout_id]).await.map_err(|error| format!("clean schedule probe layout: {error}"))?;
        if self.get_schedule(&id).await?.is_some() { return Err("schedule cleanup failed".into()); }
        Ok(())
    }
    pub async fn list_display_overrides(&self) -> Result<std::collections::HashMap<String, (u32, u32)>, String> {
        self.db().await?.query("SELECT display,width,height FROM display_overrides LIMIT 4096", &[]).await.and_then(|rows| rows.into_iter().map(|row| -> PgResult<_> { Ok((row.try_get(0)?, (row.try_get::<_, i32>(1)? as u32, row.try_get::<_, i32>(2)? as u32))) }).collect()).map_err(|error| format!("list display overrides: {error}"))
    }

    pub async fn get_display_overrides(&self) -> Result<std::collections::HashMap<String, (u32, u32)>, String> {
        self.list_display_overrides().await
    }

    pub async fn set_display_override(&self, display: &str, width: u32, height: u32) -> Result<(), String> {
        let width = width as i32; let height = height as i32;
        self.db().await?.execute("INSERT INTO display_overrides (display,width,height) VALUES ($1,$2,$3) ON CONFLICT (display) DO UPDATE SET width=EXCLUDED.width,height=EXCLUDED.height", &[&display, &width, &height]).await.map(|_| ()).map_err(|error| format!("set display override: {error}"))
    }

    pub async fn clear_display_override(&self, display: &str) -> Result<(), String> {
        self.db().await?.execute("DELETE FROM display_overrides WHERE display=$1", &[&display]).await.map(|_| ()).map_err(|error| format!("clear display override: {error}"))
    }

    pub async fn list_templates(&self) -> Result<Vec<TemplateMeta>, String> {
        self.db().await?.query("SELECT id,name,category,is_builtin,created_at,COALESCE(template_type,'page'),COALESCE(updated_at,created_at) FROM templates ORDER BY name LIMIT 4096", &[]).await.and_then(|rows| rows.into_iter().map(|row| -> PgResult<_> { Ok(TemplateMeta { id: row.try_get(0)?, name: row.try_get(1)?, category: row.try_get(2)?, is_builtin: row.try_get(3)?, created_at: row.try_get(4)?, template_type: row.try_get(5)?, updated_at: row.try_get(6)? }) }).collect()).map_err(|error| format!("list templates: {error}"))
    }

    pub async fn get_template(&self, id: &str) -> Result<Option<String>, String> {
        self.db().await?.query_opt("SELECT layout_json FROM templates WHERE id=$1", &[&id]).await.and_then(|row| row.map(|row| row.try_get(0)).transpose()).map_err(|error| format!("get template: {error}"))
    }

    pub async fn save_template(&self, id: &str, name: &str, category: &str, is_builtin: bool, layout_json: &str, created_at: &str) -> Result<(), String> {
        self.save_page_template(id, name, category, is_builtin, layout_json, created_at, "page").await
    }

    pub async fn save_page_template(&self, id: &str, name: &str, category: &str, is_builtin: bool, layout_json: &str, stamp: &str, template_type: &str) -> Result<(), String> {
        self.db().await?.execute("INSERT INTO templates (id,name,category,is_builtin,layout_json,created_at,template_type,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$6) ON CONFLICT (id) DO UPDATE SET name=EXCLUDED.name,category=EXCLUDED.category,is_builtin=EXCLUDED.is_builtin,layout_json=EXCLUDED.layout_json,template_type=EXCLUDED.template_type,updated_at=EXCLUDED.updated_at", &[&id, &name, &category, &is_builtin, &layout_json, &stamp, &template_type]).await.map(|_| ()).map_err(|error| format!("save template: {error}"))
    }

    pub async fn get_template_meta(&self, id: &str) -> Result<Option<TemplateMeta>, String> {
        self.db().await?.query_opt("SELECT id,name,category,is_builtin,created_at,COALESCE(template_type,'page'),COALESCE(updated_at,created_at) FROM templates WHERE id=$1", &[&id]).await.and_then(|row| row.map(|row| -> PgResult<_> { Ok(TemplateMeta { id: row.try_get(0)?, name: row.try_get(1)?, category: row.try_get(2)?, is_builtin: row.try_get(3)?, created_at: row.try_get(4)?, template_type: row.try_get(5)?, updated_at: row.try_get(6)? }) }).transpose()).map_err(|error| format!("get template meta: {error}"))
    }

    pub async fn delete_template(&self, id: &str) -> Result<(), String> {
        self.db().await?.execute("DELETE FROM templates WHERE id=$1 AND is_builtin=false", &[&id]).await.map(|_| ()).map_err(|error| format!("delete template: {error}"))
    }

    pub async fn display_override_template_round_trip_probe(&self) -> Result<(), String> {
        let display = format!("__postgres_override_probe_{}", Uuid::new_v4());
        self.set_display_override(&display, 1366, 768).await?;
        if self.list_display_overrides().await?.get(&display) != Some(&(1366, 768)) { return Err("display override round-trip mismatch".into()); }
        if self.get_display_overrides().await?.get(&display) != Some(&(1366, 768)) { return Err("display override compatibility lookup mismatch".into()); }
        self.clear_display_override(&display).await?;
        let template = format!("__postgres_template_probe_{}", Uuid::new_v4());
        self.save_template(&template, "PostgreSQL template probe", "probe", false, "{\"widgets\":[]}", "2026-01-01T00:00:00Z").await?;
        if self.get_template(&template).await?.as_deref() != Some("{\"widgets\":[]}") || !self.list_templates().await?.iter().any(|item| item.id == template) { return Err("template round-trip mismatch".into()); }
        self.delete_template(&template).await?;
        if self.get_template(&template).await?.is_some() { return Err("template cleanup failed".into()); }
        Ok(())
    }
    pub async fn list_widget_presets(&self, widget_type: Option<&str>) -> Result<Vec<WidgetPresetMeta>, String> {
        let rows = match widget_type {
            Some(widget_type) => self.db().await?.query("SELECT id,name,widget_type,is_builtin,created_at,updated_at,props_json FROM widget_presets WHERE widget_type=$1 ORDER BY name LIMIT 4096", &[&widget_type]).await,
            None => self.db().await?.query("SELECT id,name,widget_type,is_builtin,created_at,updated_at,props_json FROM widget_presets ORDER BY widget_type,name LIMIT 4096", &[]).await,
        }.map_err(|error| format!("list widget presets: {error}"))?;
        rows.into_iter().map(|row| -> Result<_, String> {
            let props_json: String = row.col(6)?;
            let web_type = serde_json::from_str::<serde_json::Value>(&props_json)
                .ok()
                .and_then(|props| props.get("web_type").and_then(|value| value.as_str()).map(|value| value.to_string()))
                .filter(|value| !value.is_empty());
            Ok(WidgetPresetMeta { id: row.col(0)?, name: row.col(1)?, widget_type: row.col(2)?, is_builtin: row.col(3)?, created_at: row.col(4)?, updated_at: row.col(5)?, web_type })
        }).collect()
    }

    pub async fn get_widget_preset(&self, id: &str) -> Result<Option<WidgetPreset>, String> {
        let row = self.db().await?.query_opt("SELECT id,name,widget_type,props_json,created_at,updated_at FROM widget_presets WHERE id=$1", &[&id]).await.map_err(|error| format!("get widget preset: {error}"))?;
        let Some(row) = row else { return Ok(None); };
        let assets = self.db().await?.query("SELECT id,kind,key,url FROM widget_preset_assets WHERE preset_id=$1 ORDER BY kind,key LIMIT 4096", &[&id]).await.map_err(|error| format!("get widget preset assets: {error}"))?;
        let mut props: serde_json::Value = serde_json::from_str::<serde_json::Value>(&row.col::<String>(3)?).unwrap_or(serde_json::json!({}));
        if row.col::<String>(2)? == "weather" {
            let mut icons = serde_json::Map::new();
            for asset in &assets { if asset.col::<String>(1)? == "weather_icon" { icons.insert(asset.col(2)?, serde_json::Value::String(asset.col(3)?)); } }
            if !icons.is_empty() { props["custom_icons"] = serde_json::Value::Object(icons); }
        }
        Ok(Some(WidgetPreset { id: row.col(0)?, name: row.col(1)?, widget_type: row.col(2)?, props_json: serde_json::to_string(&props).map_err(|error| format!("encode widget preset props: {error}"))?, created_at: row.col(4)?, updated_at: row.col(5)?, assets: assets.into_iter().map(|asset| -> Result<_, String> { Ok(WidgetPresetAsset { id: asset.col(0)?, preset_id: id.to_string(), kind: asset.col(1)?, key: asset.col(2)?, url: asset.col(3)? }) }).collect::<Result<_, String>>()? }))
    }

    pub async fn create_widget_preset(&self, id: &str, name: &str, widget_type: &str, props_json: &str, now: &str) -> Result<(), String> {
        self.db().await?.execute("INSERT INTO widget_presets (id,name,widget_type,props_json,created_at,updated_at,is_builtin) VALUES ($1,$2,$3,$4,$5,$6,false)", &[&id, &name, &widget_type, &props_json, &now, &now]).await.map(|_| ()).map_err(|error| format!("create widget preset: {error}"))
    }

    pub async fn update_widget_preset(&self, id: &str, name: &str, widget_type: &str, props_json: &str, now: &str) -> Result<(), String> {
        if self.db().await?.execute("UPDATE widget_presets SET name=$1,widget_type=$2,props_json=$3,updated_at=$4 WHERE id=$5", &[&name,&widget_type,&props_json,&now,&id]).await.map_err(|error| format!("update widget preset: {error}"))? == 0 { return Err("Widget preset not found".into()); }
        Ok(())
    }
    pub async fn delete_widget_preset(&self, id: &str) -> Result<(), String> {
        if self.db().await?.execute("DELETE FROM widget_presets WHERE id=$1 AND is_builtin=false", &[&id]).await.map_err(|error| format!("delete widget preset: {error}"))? == 0 { return Err("Preset not found or is built-in".into()); }
        Ok(())
    }

    pub async fn upsert_widget_preset_asset(&self, asset: &WidgetPresetAsset) -> Result<(), String> {
        self.db().await?.execute("INSERT INTO widget_preset_assets (id,preset_id,kind,key,url) VALUES ($1,$2,$3,$4,$5) ON CONFLICT (id) DO UPDATE SET kind=EXCLUDED.kind,key=EXCLUDED.key,url=EXCLUDED.url", &[&asset.id, &asset.preset_id, &asset.kind, &asset.key, &asset.url]).await.map(|_| ()).map_err(|error| format!("upsert widget preset asset: {error}"))
    }

    pub async fn delete_widget_preset_asset(&self, preset_id: &str, id: &str) -> Result<bool, String> {
        self.db().await?.execute("DELETE FROM widget_preset_assets WHERE preset_id=$1 AND id=$2", &[&preset_id, &id]).await.map(|rows| rows > 0).map_err(|error| format!("delete widget preset asset: {error}"))
    }

    pub async fn widget_preset_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_preset_probe_{}", Uuid::new_v4());
        self.create_widget_preset(&id, "PostgreSQL preset probe", "weather", "{\"units\":\"metric\"}", "2026-01-01T00:00:00Z").await?;
        let asset = WidgetPresetAsset { id: format!("{id}-asset"), preset_id: id.clone(), kind: "weather_icon".into(), key: "0".into(), url: "/icons/sunny.svg".into() };
        self.upsert_widget_preset_asset(&asset).await?;
        self.update_widget_preset(&id, "Updated PostgreSQL preset", "weather", "{\"units\":\"imperial\"}", "2026-01-02T00:00:00Z").await?;
        if self.get_widget_preset(&id).await?.ok_or("updated widget preset missing")?.name != "Updated PostgreSQL preset" { return Err("widget preset update mismatch".into()); }
        if !self.delete_widget_preset_asset(&id, &asset.id).await? { return Err("widget preset asset delete failed".into()); }
        self.delete_widget_preset(&id).await?;
        if self.get_widget_preset(&id).await?.is_some() { return Err("widget preset cleanup failed".into()); }
        Ok(())
    }


    pub async fn list_layout_sets(&self) -> Result<Vec<LayoutSetSummary>, String> {
        self.db().await?.query("SELECT ls.id, ls.name, ls.shuffle, ls.dwell_secs, ls.created_at, ls.updated_at, count(lse.id) FROM layout_sets ls LEFT JOIN layout_set_entries lse ON ls.id=lse.layout_set_id GROUP BY ls.id ORDER BY ls.name LIMIT 4096", &[]).await.and_then(|rows| rows.into_iter().map(|row| -> PgResult<_> { Ok(LayoutSetSummary { id: row.try_get(0)?, name: row.try_get(1)?, shuffle: row.try_get(2)?, dwell_secs: row.try_get::<_, i32>(3)? as u32, item_count: row.try_get::<_, i64>(6)? as u32, created_at: row.try_get(4)?, updated_at: row.try_get(5)? }) }).collect()).map_err(|error| format!("list layout sets: {error}"))
    }

    pub async fn get_layout_set(&self, id: &str) -> Result<Option<LayoutSetWithItems>, String> {
        let row = self.db().await?.query_opt("SELECT id,name,shuffle,dwell_secs,created_at,updated_at FROM layout_sets WHERE id=$1", &[&id]).await.map_err(|error| format!("get layout set: {error}"))?;
        let Some(row) = row else { return Ok(None); };
        let entries = self.db().await?.query("SELECT id,layout_id,order_index,interval_secs,publish_at,expires_at FROM layout_set_entries WHERE layout_set_id=$1 ORDER BY order_index LIMIT 4096", &[&id]).await.map_err(|error| format!("get layout set entries: {error}"))?;
        Ok(Some(LayoutSetWithItems { id: row.col(0)?, name: row.col(1)?, shuffle: row.col(2)?, dwell_secs: row.col::<i32>(3)? as u32, items: entries.into_iter().map(|entry| -> Result<_, String> { Ok(LayoutSetEntry { id: entry.col(0)?, layout_set_id: id.to_string(), layout_id: entry.col(1)?, position: entry.col::<i32>(2)? as u32, interval_secs: entry.col::<Option<i32>>(3)?.map(|value| value as u32), transition: None, publish_at: empty_to_none(entry.col::<Option<String>>(4)?), expires_at: empty_to_none(entry.col::<Option<String>>(5)?) }) }).collect::<Result<_, String>>()?, created_at: row.col(4)?, updated_at: row.col(5)? }))
    }

    pub async fn create_layout_set(&self, set: &LayoutSetWithItems) -> Result<(), String> {
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client
            .transaction()
            .await
            .map_err(|error| format!("begin layout set creation: {error}"))?;
        transaction
            .execute(
                "INSERT INTO layout_sets (id,name,shuffle,dwell_secs,created_at,updated_at) VALUES ($1,$2,$3,$4,$5,$6)",
                &[&set.id, &set.name, &set.shuffle, &(set.dwell_secs as i32), &set.created_at, &set.updated_at],
            )
            .await
            .map_err(|error| format!("create layout set: {error}"))?;
        for (position, item) in set.items.iter().enumerate() {
            let position = position as i32;
            let interval = item.interval_secs.unwrap_or(30) as i32;
            transaction
                .execute(
                    "INSERT INTO layout_set_entries (id,layout_set_id,layout_id,order_index,interval_secs,publish_at,expires_at) VALUES ($1,$2,$3,$4,$5,$6,$7)",
                    &[&item.id, &set.id, &item.layout_id, &position, &interval, &item.publish_at, &item.expires_at],
                )
                .await
                .map_err(|error| format!("create layout set entry: {error}"))?;
        }
        transaction
            .commit()
            .await
            .map_err(|error| format!("commit layout set creation: {error}"))?;
        Ok(())
    }

    pub async fn update_layout_set(&self, set: &LayoutSetWithItems) -> Result<(), String> {
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client
            .transaction()
            .await
            .map_err(|error| format!("begin layout set update: {error}"))?;
        if transaction
            .execute(
                "UPDATE layout_sets SET name=$2,shuffle=$3,dwell_secs=$4,updated_at=$5 WHERE id=$1",
                &[&set.id, &set.name, &set.shuffle, &(set.dwell_secs as i32), &set.updated_at],
            )
            .await
            .map_err(|error| format!("update layout set: {error}"))?
            == 0
        {
            transaction
                .rollback()
                .await
                .map_err(|error| format!("rollback missing layout set update: {error}"))?;
            return Err("Layout set not found".into());
        }
        transaction
            .execute("DELETE FROM layout_set_entries WHERE layout_set_id=$1", &[&set.id])
            .await
            .map_err(|error| format!("replace layout set entries: {error}"))?;
        for (position, item) in set.items.iter().enumerate() {
            let position = position as i32;
            let interval = item.interval_secs.unwrap_or(30) as i32;
            transaction
                .execute(
                    "INSERT INTO layout_set_entries (id,layout_set_id,layout_id,order_index,interval_secs,publish_at,expires_at) VALUES ($1,$2,$3,$4,$5,$6,$7)",
                    &[&item.id, &set.id, &item.layout_id, &position, &interval, &item.publish_at, &item.expires_at],
                )
                .await
                .map_err(|error| format!("update layout set entry: {error}"))?;
        }
        transaction
            .commit()
            .await
            .map_err(|error| format!("commit layout set update: {error}"))?;
        Ok(())
    }

    pub async fn delete_layout_set(&self, id: &str) -> Result<(), String> {
        if self.db().await?.execute("DELETE FROM layout_sets WHERE id=$1", &[&id]).await.map_err(|error| format!("delete layout set: {error}"))? == 0 { return Err("Layout set not found".into()); }
        Ok(())
    }

    pub async fn get_layout_sets_for_layouts(&self, layout_ids: &[String]) -> Result<std::collections::HashMap<String, LayoutSetWithItems>, String> {
        if layout_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        if layout_ids.len() > MAX_TABLE_ROWS as usize {
            return Err("too many layout ids".to_string());
        }
        let rows = self
            .db().await?
            .query(
                "SELECT ls.id,ls.name,ls.shuffle,ls.dwell_secs,ls.created_at,ls.updated_at,lse.layout_id,lse.order_index,lse.interval_secs,lse.publish_at,lse.expires_at,lse.id FROM layout_sets ls JOIN layout_set_entries lse ON lse.layout_set_id=ls.id WHERE EXISTS (SELECT 1 FROM layout_set_entries assigned WHERE assigned.layout_set_id=ls.id AND assigned.layout_id=ANY($1::text[])) LIMIT 10000",
                &[&layout_ids],
            )
            .await
            .map_err(|error| format!("get layout sets for layouts: {error}"))?;
        let mut sets = std::collections::HashMap::<String, LayoutSetWithItems>::new();
        for row in rows {
            let set_id: String = row.col(0)?;
            let layout_id: String = row.col(6)?;
            let entry = LayoutSetEntry {
                id: row.col::<String>(11).unwrap_or_else(|_| format!("{set_id}-{layout_id}")),
                layout_set_id: set_id.clone(),
                layout_id,
                position: row.col::<i32>(7)? as u32,
                interval_secs: row.col::<Option<i32>>(8)?.map(|value| value as u32),
                transition: None,
                publish_at: empty_to_none(row.col::<Option<String>>(9)?),
                expires_at: empty_to_none(row.col::<Option<String>>(10)?),
            };
            let name: String = row.col(1)?;
            let shuffle: bool = row.col(2)?;
            let dwell_secs = row.col::<i32>(3)? as u32;
            let created_at: String = row.col(4)?;
            let updated_at: String = row.col(5)?;
            sets.entry(set_id.clone()).or_insert_with(|| LayoutSetWithItems {
                id: set_id,
                name,
                shuffle,
                dwell_secs,
                items: Vec::new(),
                created_at,
                updated_at,
            }).items.push(entry);
        }
        let requested: std::collections::HashSet<&str> =
            layout_ids.iter().map(String::as_str).collect();
        let mut result = std::collections::HashMap::new();
        for set in sets.values_mut() {
            set.items.sort_by_key(|entry| entry.position);
            for entry in &set.items {
                if requested.contains(entry.layout_id.as_str()) {
                    result.entry(entry.layout_id.clone()).or_insert_with(|| set.clone());
                }
            }
        }
        Ok(result)
    }

    pub async fn add_layout_set_entry(&self, layout_set_id: &str, entry: &AddLayoutSetEntry) -> Result<(), String> {
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client.transaction().await.map_err(|error| format!("begin layout set entry add: {error}"))?;
        let id = Uuid::new_v4().to_string();
        let position = entry.position as i32;
        let interval = entry.interval_secs.unwrap_or(30) as i32;
        transaction.execute(
            "INSERT INTO layout_set_entries (id,layout_set_id,layout_id,order_index,interval_secs,publish_at,expires_at) VALUES ($1,$2,$3,$4,$5,$6,$7)",
            &[&id, &layout_set_id, &entry.layout_id, &position, &interval, &entry.publish_at, &entry.expires_at],
        ).await.map_err(|error| format!("add layout set entry: {error}"))?;
        let now = chrono::Utc::now().to_rfc3339();
        transaction.execute("UPDATE layout_sets SET updated_at=$1 WHERE id=$2", &[&now, &layout_set_id]).await.map_err(|error| format!("update layout set entry timestamp: {error}"))?;
        transaction.commit().await.map_err(|error| format!("commit layout set entry add: {error}"))?;
        Ok(())
    }

    pub async fn update_layout_set_entry(&self, entry_id: &str, update: &UpdateLayoutSetEntry) -> Result<(), String> {
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client.transaction().await.map_err(|error| format!("begin layout set entry update: {error}"))?;
        if let Some(position) = update.position {
            transaction.execute("UPDATE layout_set_entries SET order_index=$1 WHERE id=$2", &[&(position as i32), &entry_id]).await.map_err(|error| format!("update layout set entry position: {error}"))?;
        }
        if let Some(interval_secs) = update.interval_secs {
            transaction.execute("UPDATE layout_set_entries SET interval_secs=$1 WHERE id=$2", &[&(interval_secs as i32), &entry_id]).await.map_err(|error| format!("update layout set entry interval: {error}"))?;
        }
        if update.clear_publish_at {
            transaction.execute("UPDATE layout_set_entries SET publish_at=NULL WHERE id=$1", &[&entry_id]).await.map_err(|error| format!("clear layout set entry publish_at: {error}"))?;
        } else if let Some(publish_at) = update.publish_at.as_deref() {
            let publish_at = if publish_at.trim().is_empty() { None } else { Some(publish_at.to_string()) };
            transaction.execute("UPDATE layout_set_entries SET publish_at=$1 WHERE id=$2", &[&publish_at, &entry_id]).await.map_err(|error| format!("update layout set entry publish_at: {error}"))?;
        }
        if update.clear_expires_at {
            transaction.execute("UPDATE layout_set_entries SET expires_at=NULL WHERE id=$1", &[&entry_id]).await.map_err(|error| format!("clear layout set entry expires_at: {error}"))?;
        } else if let Some(expires_at) = update.expires_at.as_deref() {
            let expires_at = if expires_at.trim().is_empty() { None } else { Some(expires_at.to_string()) };
            transaction.execute("UPDATE layout_set_entries SET expires_at=$1 WHERE id=$2", &[&expires_at, &entry_id]).await.map_err(|error| format!("update layout set entry expires_at: {error}"))?;
        }
        transaction.commit().await.map_err(|error| format!("commit layout set entry update: {error}"))?;
        Ok(())
    }

    pub async fn replace_layout_set_entries(&self, layout_set_id: &str, entries: Vec<LayoutSetEntry>) -> Result<(), String> {
        if entries.len() > MAX_TABLE_ROWS as usize {
            return Err("too many layout set entries".to_string());
        }
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client.transaction().await.map_err(|error| format!("begin layout set entry replacement: {error}"))?;
        transaction.execute("DELETE FROM layout_set_entries WHERE layout_set_id=$1", &[&layout_set_id]).await.map_err(|error| format!("delete replaced layout set entries: {error}"))?;
        for item in &entries {
            let position = item.position as i32;
            let interval = item.interval_secs.unwrap_or(30) as i32;
            transaction.execute("INSERT INTO layout_set_entries (id,layout_set_id,layout_id,order_index,interval_secs,publish_at,expires_at) VALUES ($1,$2,$3,$4,$5,$6,$7)", &[&item.id, &layout_set_id, &item.layout_id, &position, &interval, &item.publish_at, &item.expires_at]).await.map_err(|error| format!("insert replacement layout set entry: {error}"))?;
        }
        let now = chrono::Utc::now().to_rfc3339();
        transaction.execute("UPDATE layout_sets SET updated_at=$1 WHERE id=$2", &[&now, &layout_set_id]).await.map_err(|error| format!("update replaced layout set timestamp: {error}"))?;
        transaction.commit().await.map_err(|error| format!("commit layout set entry replacement: {error}"))?;
        Ok(())
    }

    pub async fn layout_set_round_trip_probe(&self) -> Result<(), String> {
        let layout_id = format!("__postgres_set_layout_probe_{}", Uuid::new_v4());
        let layout_id_two = format!("__postgres_set_layout_probe_two_{}", Uuid::new_v4());
        let set_id = format!("__postgres_layout_set_probe_{}", Uuid::new_v4());
        self.db().await?.execute("INSERT INTO layouts (id,name,created_at,updated_at) VALUES ($1,$2,$3,$4)", &[&layout_id, &"Set item probe", &"2026-01-01T00:00:00Z", &"2026-01-01T00:00:00Z"]).await.map_err(|error| format!("create set probe layout: {error}"))?;
        self.db().await?.execute("INSERT INTO layouts (id,name,created_at,updated_at) VALUES ($1,$2,$3,$4)", &[&layout_id_two, &"Set item probe two", &"2026-01-01T00:00:00Z", &"2026-01-01T00:00:00Z"]).await.map_err(|error| format!("create second set probe layout: {error}"))?;
        let set = LayoutSetWithItems { id: set_id.clone(), name: "PostgreSQL layout set probe".into(), shuffle: true, dwell_secs: 45, items: vec![LayoutSetEntry { id: format!("{set_id}-entry"), layout_set_id: set_id.clone(), layout_id: layout_id.clone(), position: 0, interval_secs: Some(12), transition: None, publish_at: None, expires_at: None }], created_at: "2026-01-01T00:00:00Z".into(), updated_at: "2026-01-01T00:00:00Z".into() };
        self.create_layout_set(&set).await?;
        let stored = self.get_layout_set(&set_id).await?.ok_or("layout set missing")?;
        if stored.name != set.name || !stored.shuffle || stored.dwell_secs != 45 || stored.items.len() != 1 || stored.items[0].interval_secs != Some(12) { return Err("layout set round-trip mismatch".into()); }
        self.add_layout_set_entry(&set_id, &AddLayoutSetEntry { layout_id: layout_id_two.clone(), position: 1, interval_secs: Some(18), publish_at: None, expires_at: None }).await?;
        let with_entry = self.get_layout_set(&set_id).await?.ok_or("layout set entry missing")?;
        if with_entry.items.len() != 2 { return Err("layout set entry add mismatch".into()); }
        self.update_layout_set_entry(&with_entry.items[1].id, &UpdateLayoutSetEntry { position: Some(3), interval_secs: Some(20), publish_at: None, expires_at: None, clear_publish_at: false, clear_expires_at: false }).await?;
        let indexed = self.get_layout_set(&set_id).await?.ok_or("updated layout set entry missing")?;
        if indexed.items.iter().find(|item| item.id == with_entry.items[1].id).and_then(|item| item.interval_secs) != Some(20) { return Err("layout set entry update mismatch".into()); }
        let matching = self.get_layout_sets_for_layouts(&[layout_id.clone(), layout_id_two.clone()]).await?;
        if !matching.contains_key(&layout_id) || !matching.contains_key(&layout_id_two) { return Err("layout sets by layout lookup mismatch".into()); }
        self.replace_layout_set_entries(&set_id, vec![indexed.items[0].clone()]).await?;
        if self.get_layout_set(&set_id).await?.ok_or("replaced layout set missing")?.items.len() != 1 { return Err("layout set entry replacement mismatch".into()); }
        let mut updated = stored; updated.name = "Updated set".into(); updated.items[0].interval_secs = Some(20); self.update_layout_set(&updated).await?;
        if self.get_layout_set(&set_id).await?.ok_or("updated set missing")?.name != "Updated set" { return Err("layout set update mismatch".into()); }
        self.delete_layout_set(&set_id).await?;
        self.db().await?.execute("DELETE FROM layouts WHERE id=$1", &[&layout_id]).await.map_err(|error| format!("clean set probe layout: {error}"))?;
        self.db().await?.execute("DELETE FROM layouts WHERE id=$1", &[&layout_id_two]).await.map_err(|error| format!("clean second set probe layout: {error}"))?;
        if !self.list_layout_sets().await?.iter().all(|item| item.id != set_id) { return Err("layout set cleanup failed".into()); }
        Ok(())
    }
    async fn load_layout_widgets(&self, layout_id: &str) -> Result<Vec<crate::models::Widget>, String> {
        let rows = self.db().await?.query("SELECT id, widget_type, x, y, w, h, z, props FROM widgets WHERE layout_id=$1 ORDER BY z ASC, id ASC LIMIT 10000", &[&layout_id]).await.map_err(|error| format!("load layout widgets: {error}"))?;
        rows.into_iter().map(|row| -> Result<_, String> { Ok({
            let id: String = row.col(0)?;
            let wire: String = row.col(1)?;
            let mut props: serde_json::Value = serde_json::from_str::<serde_json::Value>(&row.col::<String>(7)?).unwrap_or(serde_json::Value::Object(Default::default()));
            // An unknown stored type (e.g. from a newer server or a removed add-on) must not make the
            // whole layout unreadable: fall back to a Text widget, as the old SQLite layer did, and keep
            // the original type in the props so nothing is lost.
            let widget_type = crate::widget_registry::widget_type_from_wire(&wire);
            if crate::widget_registry::resolve(&wire).is_none() {
                log::warn!("layout {layout_id}: widget {id} has unknown type {wire:?}; showing it as text");
                if let Some(map) = props.as_object_mut() {
                    map.entry("unknown_widget_type").or_insert_with(|| serde_json::Value::String(wire.clone()));
                }
            }
            crate::models::Widget { id, widget_type, x: row.col::<f64>(2)? as f32, y: row.col::<f64>(3)? as f32, w: row.col::<f64>(4)? as f32, h: row.col::<f64>(5)? as f32, z: row.col(6)?, props }
        }) }).collect()
    }

    fn layout_from_row(row: &tokio_postgres::Row) -> Result<Layout, String> {
        let items = serde_json::from_str(&row.col::<String>(9)?).unwrap_or_default();
        let theme_text: Option<String> = row.col(12)?;
        let interactive_theme = theme_text.and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() { None } else { serde_json::from_str(trimmed).ok() }
        });
        let kind = row.col::<Option<String>>(13)?.filter(|value| !value.trim().is_empty()).unwrap_or_else(|| if row.col::<bool>(2).unwrap_or(false) { "interactive".into() } else { "signage".into() });
        Ok(Layout { id: row.col(0)?, name: row.col(1)?, interactive: row.col(2)?, page_type: row.col(3)?, timing_mode: row.col(4)?, duration: row.col::<i32>(5)?.max(1), shuffle: row.col(6)?, canvas_orientation: row.col(7)?, folder_id: row.col(8)?, items, created_at: row.col(10)?, updated_at: row.col(11)?, widgets: Vec::new(), data_capture: None, interactive_theme, kind, publish_at: empty_to_none(row.col::<Option<String>>(14).ok().flatten()), expires_at: empty_to_none(row.col::<Option<String>>(15).ok().flatten()) })
    }

    pub async fn list_layouts(&self) -> Result<Vec<Layout>, String> {
        let rows = self.db().await?.query("SELECT id, name, interactive, page_type, timing_mode, duration, shuffle, canvas_orientation, folder_id, items, created_at, updated_at, interactive_theme, kind, publish_at, expires_at FROM layouts ORDER BY updated_at DESC LIMIT 10000", &[]).await.map_err(|error| format!("list layouts: {error}"))?;
        let mut layouts = Vec::with_capacity(rows.len());
        for row in rows {
            let mut layout = Self::layout_from_row(&row)?;
            layout.widgets = self.load_layout_widgets(&layout.id).await?;
            layouts.push(layout);
        }
        Ok(layouts)
    }

    pub async fn get_layout(&self, id: &str) -> Result<Option<Layout>, String> {
        let row = self.db().await?.query_opt("SELECT id, name, interactive, page_type, timing_mode, duration, shuffle, canvas_orientation, folder_id, items, created_at, updated_at, interactive_theme, kind, publish_at, expires_at FROM layouts WHERE id=$1", &[&id]).await.map_err(|error| format!("get layout: {error}"))?;
        match row {
            Some(row) => { let mut layout = Self::layout_from_row(&row)?; layout.widgets = self.load_layout_widgets(&layout.id).await?; Ok(Some(layout)) }
            None => Ok(None),
        }
    }

    pub async fn save_layout(&self, layout: &Layout) -> Result<(), String> {
        let items = serde_json::to_string(&layout.items).map_err(|error| format!("encode layout items: {error}"))?;
        let interactive_theme = layout.interactive_theme.as_ref().map(|value| value.to_string());
        let kind = if layout.kind.trim().is_empty() { if layout.interactive { "interactive" } else { "signage" } } else { layout.kind.as_str() };
        self.db().await?.execute("INSERT INTO layouts (id,name,interactive,page_type,timing_mode,duration,shuffle,canvas_orientation,folder_id,items,created_at,updated_at,interactive_theme,kind,publish_at,expires_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16) ON CONFLICT (id) DO UPDATE SET name=EXCLUDED.name, interactive=EXCLUDED.interactive, page_type=EXCLUDED.page_type, timing_mode=EXCLUDED.timing_mode, duration=EXCLUDED.duration, shuffle=EXCLUDED.shuffle, canvas_orientation=EXCLUDED.canvas_orientation, folder_id=EXCLUDED.folder_id, items=EXCLUDED.items, updated_at=EXCLUDED.updated_at, interactive_theme=EXCLUDED.interactive_theme, kind=EXCLUDED.kind, publish_at=EXCLUDED.publish_at, expires_at=EXCLUDED.expires_at", &[&layout.id, &layout.name, &layout.interactive, &layout.page_type, &layout.timing_mode, &layout.duration, &layout.shuffle, &layout.canvas_orientation, &layout.folder_id, &items, &layout.created_at, &layout.updated_at, &interactive_theme, &kind, &layout.publish_at, &layout.expires_at]).await.map_err(|error| format!("save layout: {error}"))?;
        self.db().await?.execute("DELETE FROM widgets WHERE layout_id=$1", &[&layout.id]).await.map_err(|error| format!("replace layout widgets: {error}"))?;
        for widget in &layout.widgets {
            let widget_type = serde_json::to_value(&widget.widget_type).map_err(|error| format!("encode widget type: {error}"))?.as_str().unwrap_or("text").to_string();
            let props = widget.props.to_string();
            let x = widget.x as f64; let y = widget.y as f64; let w = widget.w as f64; let h = widget.h as f64;
            self.db().await?.execute("INSERT INTO widgets (id,layout_id,widget_type,x,y,w,h,z,props) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)", &[&widget.id, &layout.id, &widget_type, &x, &y, &w, &h, &widget.z, &props]).await.map_err(|error| format!("save layout widget: {error}"))?;
        }
        Ok(())
    }

    pub async fn publish_layout_revision(&self, layout: &Layout, published_by: Option<&str>) -> Result<LayoutRevision, String> {
        let revision: i64 = self.db().await?
            .query_one("SELECT COALESCE(MAX(revision), 0) + 1 FROM layout_revisions WHERE layout_id=$1", &[&layout.id])
            .await
            .map_err(|error| format!("next layout revision: {error}"))?
            .col(0)?;
        let created_at = chrono::Utc::now().to_rfc3339();
        let snapshot = serde_json::to_string(layout).map_err(|error| format!("encode layout revision: {error}"))?;
        self.db().await?.execute("INSERT INTO layout_revisions (layout_id, revision, snapshot, created_at, published_by) VALUES ($1,$2,$3,$4,$5)", &[&layout.id, &revision, &snapshot, &created_at, &published_by]).await.map_err(|error| format!("publish layout revision: {error}"))?;
        Ok(LayoutRevision { layout_id: layout.id.clone(), revision, snapshot: layout.clone(), created_at, published_by: published_by.map(str::to_string) })
    }

    pub async fn list_layout_revisions(&self, layout_id: &str) -> Result<Vec<LayoutRevision>, String> {
        let rows = self.db().await?.query("SELECT revision, snapshot, created_at, published_by FROM layout_revisions WHERE layout_id=$1 ORDER BY revision DESC LIMIT 1000", &[&layout_id]).await.map_err(|error| format!("list layout revisions: {error}"))?;
        rows.into_iter().map(|row| {
            let snapshot: String = row.try_get(1).map_err(|error| format!("read column 1: {error}"))?;
            Ok(LayoutRevision { layout_id: layout_id.to_string(), revision: row.try_get(0).map_err(|error| format!("read column 0: {error}"))?, snapshot: serde_json::from_str(&snapshot).map_err(|error| format!("decode layout revision: {error}"))?, created_at: row.try_get(2).map_err(|error| format!("read column 2: {error}"))?, published_by: row.try_get(3).map_err(|error| format!("read column 3: {error}"))? })
        }).collect()
    }

    pub async fn get_published_layout(&self, layout_id: &str) -> Result<Option<Layout>, String> {
        let row = self.db().await?.query_opt("SELECT snapshot FROM layout_revisions WHERE layout_id=$1 ORDER BY revision DESC LIMIT 1", &[&layout_id]).await.map_err(|error| format!("get published layout: {error}"))?;
        let Some(row) = row else { return Ok(None); };
        let mut layout: Layout = serde_json::from_str(row.col::<&str>(0)?).map_err(|error| format!("decode published layout: {error}"))?;
        // Publish/expiry windows live on the draft row so operators can change
        // them without republishing the visual snapshot.
        if let Some(draft) = self.get_layout(layout_id).await? {
            layout.publish_at = draft.publish_at;
            layout.expires_at = draft.expires_at;
        }
        Ok(Some(layout))
    }

    pub async fn delete_layout(&self, id: &str) -> Result<(), String> {
        self.db().await?.execute("UPDATE client_displays SET assigned_layout_id=NULL WHERE assigned_layout_id=$1", &[&id]).await.map_err(|error| format!("clear display layout: {error}"))?;
        self.db().await?.execute("UPDATE clients SET active_layout_id=NULL, assigned_layout_id=NULL WHERE active_layout_id=$1 OR assigned_layout_id=$1", &[&id]).await.map_err(|error| format!("clear client layout: {error}"))?;
        if self.db().await?.execute("DELETE FROM layouts WHERE id=$1", &[&id]).await.map_err(|error| format!("delete layout: {error}"))? == 0 { return Err("Layout not found".into()); }
        Ok(())
    }

    pub async fn layout_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_layout_probe_{}", Uuid::new_v4());
        let widget = Widget { id: "probe-widget".into(), widget_type: WidgetType::Text, x: 0.1, y: 0.2, w: 0.5, h: 0.3, z: 1, props: serde_json::json!({"text": "hello"}) };
        let layout = Layout { id: id.clone(), name: "PostgreSQL layout probe".into(), widgets: vec![widget], interactive: true, canvas_orientation: "portrait".into(), folder_id: None, page_type: "single".into(), timing_mode: "global".into(), duration: 15, shuffle: false, items: vec![], created_at: "2026-01-01T00:00:00Z".into(), updated_at: "2026-01-01T00:00:00Z".into(), data_capture: None, interactive_theme: Some(serde_json::json!({"version": 1, "preset": "dark"})), kind: "interactive".into(), publish_at: None, expires_at: None };
        self.save_layout(&layout).await?;
        let stored = self.get_layout(&id).await?.ok_or("layout missing")?;
        if stored.name != layout.name || !stored.interactive || stored.canvas_orientation != "portrait" || stored.widgets.len() != 1 || stored.widgets[0].widget_type != WidgetType::Text || stored.widgets[0].props["text"] != "hello" || stored.interactive_theme.as_ref().and_then(|value| value.get("version")).and_then(|value| value.as_i64()) != Some(1) || !self.list_layouts().await?.iter().any(|item| item.id == id && item.interactive_theme.as_ref().and_then(|value| value.get("preset")).and_then(|value| value.as_str()) == Some("dark")) { return Err("layout round-trip mismatch".into()); }
        self.delete_layout(&id).await?;
        if self.get_layout(&id).await?.is_some() { return Err("layout cleanup failed".into()); }
        Ok(())
    }
    pub async fn list_layout_folders(&self) -> Result<Vec<LayoutFolder>, String> {
        self.db().await?
            .query("SELECT id, name, parent_id, created_at, updated_at FROM layout_folders ORDER BY COALESCE(parent_id, ''), name ASC LIMIT 10000", &[])
            .await
            .and_then(|rows| rows.into_iter().map(|row| -> PgResult<_> { Ok(LayoutFolder { id: row.try_get(0)?, name: row.try_get(1)?, parent_id: row.try_get(2)?, created_at: row.try_get(3)?, updated_at: row.try_get(4)? }) }).collect())
            .map_err(|error| format!("list layout folders: {error}"))
    }

    pub async fn get_layout_folder(&self, id: &str) -> Result<Option<LayoutFolder>, String> {
        self.db().await?
            .query_opt("SELECT id, name, parent_id, created_at, updated_at FROM layout_folders WHERE id=$1", &[&id])
            .await
            .and_then(|row| row.map(|row| Ok(LayoutFolder { id: row.try_get(0)?, name: row.try_get(1)?, parent_id: row.try_get(2)?, created_at: row.try_get(3)?, updated_at: row.try_get(4)? })).transpose())
            .map_err(|error| format!("get layout folder: {error}"))
    }

    pub async fn save_layout_folder(&self, folder: &LayoutFolder) -> Result<(), String> {
        let name = folder.name.trim();
        if name.is_empty() || name.len() > 120 {
            return Err("Folder name must be between 1 and 120 characters".into());
        }
        if let Some(parent_id) = folder.parent_id.as_deref() {
            if parent_id == folder.id || !self.db().await?.query_one("SELECT EXISTS(SELECT 1 FROM layout_folders WHERE id=$1)", &[&parent_id]).await.map_err(|error| format!("validate parent folder: {error}"))?.col::<bool>(0)? {
                return Err("Invalid parent folder".into());
            }
        }
        self.db().await?
            .execute("INSERT INTO layout_folders (id,name,parent_id,created_at,updated_at) VALUES ($1,$2,$3,$4,$5) ON CONFLICT (id) DO UPDATE SET name=EXCLUDED.name, parent_id=EXCLUDED.parent_id, updated_at=EXCLUDED.updated_at", &[&folder.id, &name, &folder.parent_id, &folder.created_at, &folder.updated_at])
            .await
            .map(|_| ())
            .map_err(|error| format!("save layout folder: {error}"))
    }

    pub async fn delete_layout_folder(&self, id: &str) -> Result<(), String> {
        let counts = self.db().await?.query_one("SELECT (SELECT count(*) FROM layouts WHERE folder_id=$1), (SELECT count(*) FROM layout_folders WHERE parent_id=$1)", &[&id]).await.map_err(|error| format!("check layout folder: {error}"))?;
        if counts.col::<i64>(0)? > 0 || counts.col::<i64>(1)? > 0 {
            return Err("Folder must be empty before it can be deleted".into());
        }
        if self.db().await?.execute("DELETE FROM layout_folders WHERE id=$1", &[&id]).await.map_err(|error| format!("delete layout folder: {error}"))? == 0 {
            return Err("Folder not found".into());
        }
        Ok(())
    }

    pub async fn layout_folder_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_folder_probe_{}", Uuid::new_v4());
        let folder = LayoutFolder { id: id.clone(), name: " Probe Folder ".into(), parent_id: None, created_at: "2026-01-01T00:00:00Z".into(), updated_at: "2026-01-01T00:00:00Z".into() };
        self.save_layout_folder(&folder).await?;
        let stored = self.get_layout_folder(&id).await?.ok_or("layout folder missing")?;
        if stored.name != "Probe Folder" || self.list_layout_folders().await?.iter().all(|item| item.id != id) {
            return Err("layout folder round-trip mismatch".into());
        }
        self.delete_layout_folder(&id).await?;
        if self.get_layout_folder(&id).await?.is_some() {
            return Err("layout folder cleanup failed".into());
        }
        Ok(())
    }

    pub async fn upsert_news_feed(
        &self,
        url: &str,
        title: &str,
        headlines_json: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> Result<(), String> {
        let now = chrono::Utc::now().to_rfc3339();
        self.db().await?
            .execute(
                "INSERT INTO news_feeds (url, title, headlines_json, last_fetched_at, last_error, etag, last_modified) VALUES ($1,$2,$3,$4,NULL,$5,$6) ON CONFLICT (url) DO UPDATE SET title=EXCLUDED.title, headlines_json=EXCLUDED.headlines_json, last_fetched_at=EXCLUDED.last_fetched_at, last_error=NULL, etag=EXCLUDED.etag, last_modified=EXCLUDED.last_modified",
                &[&url, &title, &headlines_json, &now, &etag, &last_modified],
            )
            .await
            .map(|_| ())
            .map_err(|error| format!("upsert news feed: {error}"))
    }

    pub async fn record_news_feed_error(&self, url: &str, error: &str) -> Result<(), String> {
        let now = chrono::Utc::now().to_rfc3339();
        self.db().await?
            .execute(
                "INSERT INTO news_feeds (url, last_fetched_at, last_error) VALUES ($1,$2,$3) ON CONFLICT (url) DO UPDATE SET last_fetched_at=EXCLUDED.last_fetched_at, last_error=EXCLUDED.last_error",
                &[&url, &now, &error],
            )
            .await
            .map(|_| ())
            .map_err(|db_error| format!("record news feed error: {db_error}"))
    }

    pub async fn get_news_feed(&self, url: &str) -> Result<Option<NewsFeed>, String> {
        self.db().await?
            .query_opt("SELECT url, title, headlines_json, last_fetched_at, last_error, etag, last_modified FROM news_feeds WHERE url=$1", &[&url])
            .await
            .and_then(|row| row.map(|row| Ok(NewsFeed { url: row.try_get(0)?, title: row.try_get(1)?, headlines_json: row.try_get(2)?, last_fetched_at: row.try_get(3)?, last_error: row.try_get(4)?, etag: row.try_get(5)?, last_modified: row.try_get(6)? })).transpose())
            .map_err(|error| format!("get news feed: {error}"))
    }

    pub async fn ensure_news_feed_registered(&self, url: &str) -> Result<Option<NewsFeed>, String> {
        self.db().await?.execute("INSERT INTO news_feeds (url,last_fetched_at) VALUES ($1,'') ON CONFLICT (url) DO NOTHING", &[&url]).await.map_err(|error| format!("ensure news feed registered: {error}"))?;
        self.get_news_feed(url).await
    }
    pub async fn list_news_feeds(&self) -> Result<Vec<NewsFeed>, String> {
        self.db().await?
            .query("SELECT url, title, headlines_json, last_fetched_at, last_error, etag, last_modified FROM news_feeds ORDER BY url ASC LIMIT 4096", &[])
            .await
            .and_then(|rows| rows.into_iter().map(|row| -> PgResult<_> { Ok(NewsFeed { url: row.try_get(0)?, title: row.try_get(1)?, headlines_json: row.try_get(2)?, last_fetched_at: row.try_get(3)?, last_error: row.try_get(4)?, etag: row.try_get(5)?, last_modified: row.try_get(6)? }) }).collect())
            .map_err(|error| format!("list news feeds: {error}"))
    }

    pub async fn mark_news_feed_fetched(&self, url: &str, fetched_at: &str) -> Result<(), String> {
        self.db().await?
            .execute("UPDATE news_feeds SET last_fetched_at=$1, last_error=NULL WHERE url=$2", &[&fetched_at, &url])
            .await
            .map(|_| ())
            .map_err(|error| format!("mark news feed fetched: {error}"))
    }

    pub async fn get_news_feeds_needing_refresh(&self, max_age_secs: i64) -> Result<Vec<NewsFeed>, String> {
        let max_age_secs = max_age_secs as f64;
        self.db().await?
            .query(
                "SELECT url, title, headlines_json, last_fetched_at, last_error, etag, last_modified FROM news_feeds WHERE last_fetched_at='' OR last_fetched_at::timestamptz < now() - ($1::double precision * interval '1 second') ORDER BY url ASC LIMIT 4096",
                &[&max_age_secs],
            )
            .await
            .and_then(|rows| rows.into_iter().map(|row| -> PgResult<_> { Ok(NewsFeed { url: row.try_get(0)?, title: row.try_get(1)?, headlines_json: row.try_get(2)?, last_fetched_at: row.try_get(3)?, last_error: row.try_get(4)?, etag: row.try_get(5)?, last_modified: row.try_get(6)? }) }).collect())
            .map_err(|error| format!("list news feeds needing refresh: {error}"))
    }

    pub async fn news_feed_round_trip_probe(&self) -> Result<(), String> {
        let url = format!("https://news-probe.invalid/{}.xml", Uuid::new_v4());
        if self.ensure_news_feed_registered(&url).await?.is_none() { return Err("news feed registration failed".into()); }
        self.upsert_news_feed(&url, "Probe feed", "[{\"title\":\"hello\"}]", Some("etag-1"), Some("modified-1")).await?;
        let feed = self.get_news_feed(&url).await?.ok_or("news feed missing")?;
        if feed.title != "Probe feed" || feed.headlines_json != "[{\"title\":\"hello\"}]" || feed.etag.as_deref() != Some("etag-1") || feed.last_error.is_some() {
            return Err("news feed round-trip mismatch".into());
        }
        self.record_news_feed_error(&url, "temporary failure").await?;
        if self.get_news_feed(&url).await?.ok_or("news error feed missing")?.last_error.as_deref() != Some("temporary failure") {
            return Err("news feed error round-trip mismatch".into());
        }
        self.mark_news_feed_fetched(&url, &chrono::Utc::now().to_rfc3339()).await?;
        if !self.get_news_feeds_needing_refresh(3600).await?.iter().all(|feed| feed.url != url) {
            return Err("fresh news feed was incorrectly marked for refresh".into());
        }
        if self.db().await?.execute("DELETE FROM news_feeds WHERE url=$1", &[&url]).await.map_err(|error| format!("clean news feed probe: {error}"))? != 1 {
            return Err("news feed cleanup affected the wrong number of rows".into());
        }
        Ok(())
    }

    pub async fn list_registered_clients(&self) -> Result<Vec<RegisteredClientTuple>, String> {
        self.db().await?
            .query(
                "SELECT id, name, address, role, version, uptime_seconds, cpu_usage, memory_used, memory_total, disk_used, disk_total, active_layout_id, assigned_layout_id, last_seen, enrolled, last_command_result, last_command_at, max_displays, installer_detected_max_displays, touch_binding, theme, is_virtual, site, building FROM clients ORDER BY last_seen DESC LIMIT 10000",
                &[],
            )
            .await
            .and_then(|rows| rows.iter().map(registered_client_tuple).collect())
            .map_err(|error| format!("list registered clients: {error}"))
    }

    /// One registered client by id (registration answers with it; it used to load every client to find one).
    pub async fn get_registered_client(&self, id: &str) -> Result<Option<RegisteredClientTuple>, String> {
        self.db().await?
            .query_opt(
                "SELECT id, name, address, role, version, uptime_seconds, cpu_usage, memory_used, memory_total, disk_used, disk_total, active_layout_id, assigned_layout_id, last_seen, enrolled, last_command_result, last_command_at, max_displays, installer_detected_max_displays, touch_binding, theme, is_virtual, site, building FROM clients WHERE id = $1",
                &[&id],
            )
            .await
            .and_then(|row| row.as_ref().map(registered_client_tuple).transpose())
            .map_err(|error| format!("get registered client: {error}"))
    }

    pub async fn registered_clients_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_registered_clients_probe_{}", Uuid::new_v4());
        let client = ClientRegistration {
            id: id.clone(), name: "PostgreSQL registered clients probe".into(), address: "127.0.0.1".into(), role: "player".into(),
            version: Some("probe".into()), uptime_seconds: Some(7), cpu_usage: Some(3.5), cpu_temp: None, memory_used: Some(10), memory_total: Some(20),
            disk_used: Some(30), disk_total: Some(40), active_layout_id: Some("active-layout".into()), last_seen: "2026-01-01T00:00:00Z".into(),
            last_command_result: Some("ok".into()), last_command_at: Some("2026-01-01T00:00:00Z".into()), installer_detected_max_displays: Some(2),
            touch_binding: Some("{}".into()), theme: Some("dark".into()), max_displays: Some(2),
            client_auth_token_hash: None,
        };
        self.register_client(&client, &[]).await?;
        self.set_client_assignment(&id, Some("assigned-layout")).await?;
        let rows = self.list_registered_clients().await?;
        let row = rows.into_iter().find(|row| row.0 == id).ok_or("registered client missing from list")?;
        if row.1 != client.name || row.2 != client.address || row.4.as_deref() != Some("probe") || row.5 != Some(7) || row.6 != Some(3.5) || row.11.as_deref() != Some("active-layout") || row.12.as_deref() != Some("assigned-layout") || row.14 != 0 || row.17 != Some(2) || row.18 != Some(2) || row.21 != 0 {
            return Err("registered client list round-trip mismatch".into());
        }
        let deleted = self.db().await?.execute("DELETE FROM clients WHERE id=$1", &[&id]).await
            .map_err(|error| format!("clean registered clients probe: {error}"))?;
        if deleted != 1 {
            return Err(format!("expected one deleted registered clients probe row, got {deleted}"));
        }
        Ok(())
    }

    pub async fn get_display_control(
        &self,
        client_id: &str,
        display_index: i64,
    ) -> Result<Option<(Option<String>, Option<String>, Option<i64>, Option<i64>, Option<f64>, bool, String, String)>, String> {
        let display_index = display_index as i32;
        self.db().await?
            .query_opt(
                "SELECT connector, label, width, height, refresh_rate, enabled, orientation, control_method FROM client_displays WHERE client_id=$1 AND display_index=$2",
                &[&client_id, &display_index],
            )
            .await
            .map_err(|error| format!("get display control: {error}"))?
            .map(|row| -> Result<_, String> {
                Ok((
                    row.col(0)?,
                    row.col(1)?,
                    row.col::<Option<i32>>(2)?.map(|value| value as i64),
                    row.col::<Option<i32>>(3)?.map(|value| value as i64),
                    row.col::<Option<f64>>(4)?,
                    row.col(5)?,
                    row.col(6)?,
                    row.col(7)?,
                ))
            })
            .transpose()
    }

    pub async fn set_display_control_method(
        &self,
        client_id: &str,
        display_index: i64,
        method: &str,
    ) -> Result<usize, String> {
        let display_index = display_index as i32;
        self.db().await?
            .execute(
                "UPDATE client_displays SET control_method=$1 WHERE client_id=$2 AND display_index=$3",
                &[&method, &client_id, &display_index],
            )
            .await
            .map(|rows| rows as usize)
            .map_err(|error| format!("set display control method: {error}"))
    }

    pub async fn persist_display_watchdog_health(
        &self,
        client_id: &str,
        samples: &[crate::display_watchdog::WatchdogDisplayHealth],
    ) -> Result<(), String> {
        if samples.is_empty() {
            return Ok(());
        }
        let client = self.db().await?;
        for sample in samples {
            let display_index = sample.display_index as i32;
            client
                .execute(
                    "UPDATE client_displays SET health=$1, health_since=$2, watchdog_last_recovery=$3, watchdog_reason=$4 WHERE client_id=$5 AND display_index=$6",
                    &[
                        &sample.health,
                        &sample.health_since,
                        &sample.last_recovery_at,
                        &sample.reason,
                        &client_id,
                        &display_index,
                    ],
                )
                .await
                .map_err(|error| format!("persist display watchdog health: {error}"))?;
        }
        Ok(())
    }

    pub async fn get_display_watchdog_static(
        &self,
        client_id: &str,
        display_index: i64,
    ) -> Result<Option<bool>, String> {
        let display_index = display_index as i32;
        self.db()
            .await?
            .query_opt(
                "SELECT watchdog_static FROM client_displays WHERE client_id=$1 AND display_index=$2",
                &[&client_id, &display_index],
            )
            .await
            .map_err(|error| format!("get display watchdog_static: {error}"))?
            .map(|row| row.col::<Option<bool>>(0).map(|value| value.unwrap_or(false)))
            .transpose()
    }

    pub async fn set_display_watchdog_static(
        &self,
        client_id: &str,
        display_index: i64,
        watchdog_static: bool,
    ) -> Result<usize, String> {
        let display_index = display_index as i32;
        self.db()
            .await?
            .execute(
                "UPDATE client_displays SET watchdog_static=$1 WHERE client_id=$2 AND display_index=$3",
                &[&watchdog_static, &client_id, &display_index],
            )
            .await
            .map(|rows| rows as usize)
            .map_err(|error| format!("set display watchdog_static: {error}"))
    }

    pub async fn get_display_watchdog_state(
        &self,
        client_id: &str,
        display_index: i64,
    ) -> Result<Option<(Option<String>, Option<String>, Option<String>, bool, Option<String>)>, String>
    {
        let display_index = display_index as i32;
        self.db()
            .await?
            .query_opt(
                "SELECT health, health_since, watchdog_last_recovery, watchdog_static, watchdog_reason FROM client_displays WHERE client_id=$1 AND display_index=$2",
                &[&client_id, &display_index],
            )
            .await
            .map_err(|error| format!("get display watchdog state: {error}"))?
            .map(|row| -> Result<_, String> {
                Ok((
                    row.col(0)?,
                    row.col(1)?,
                    row.col(2)?,
                    row.col::<Option<bool>>(3)?.unwrap_or(false),
                    row.col(4)?,
                ))
            })
            .transpose()
    }

    pub async fn set_display_orientation(
        &self,
        client_id: &str,
        display_index: i64,
        orientation: &str,
    ) -> Result<usize, String> {
        let display_index = display_index as i32;
        self.db().await?
            .execute(
                "UPDATE client_displays SET orientation=$1 WHERE client_id=$2 AND display_index=$3",
                &[&orientation, &client_id, &display_index],
            )
            .await
            .map(|rows| rows as usize)
            .map_err(|error| format!("set display orientation: {error}"))
    }

    pub async fn get_display_assignment_and_last_seen(
        &self,
        client_id: &str,
        display_index: i64,
    ) -> Result<(Option<String>, String), String> {
        let display_index = display_index as i32;
        self.db().await?
            .query_opt(
                "SELECT assigned_layout_id, last_seen FROM client_displays WHERE client_id=$1 AND display_index=$2",
                &[&client_id, &display_index],
            )
            .await
            .map_err(|error| format!("get display assignment: {error}"))?
            .map(|row| -> Result<_, String> { Ok((row.col(0)?, row.col(1)?)) })
            .transpose()?
            .ok_or_else(|| "Display not found".to_string())
    }

    pub async fn display_control_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_display_control_probe_{}", Uuid::new_v4());
        let client = ClientRegistration {
            id: id.clone(), name: "PostgreSQL display control probe".into(), address: "127.0.0.1".into(), role: "player".into(),
            version: None, uptime_seconds: None, cpu_usage: None, cpu_temp: None, memory_used: None, memory_total: None,
            disk_used: None, disk_total: None, active_layout_id: None, last_seen: "1970-01-01T00:00:00Z".into(),
            last_command_result: None, last_command_at: None, installer_detected_max_displays: None,
            touch_binding: None, theme: None, max_displays: None,
            client_auth_token_hash: None,
        };
        self.register_client(&client, &[ClientDisplayRegistration { display_index: 0, connector: Some("HDMI-A-1".into()), label: Some("Probe".into()), width: Some(1920), height: Some(1080), refresh_rate: Some(60.0), enabled: Some(true), last_error: None, display_key: None, gpu: None, gpu_driver: None, drm_device: None }]).await?;
        let control = self.get_display_control(&id, 0).await?.ok_or("display control probe row missing")?;
        if control.0.as_deref() != Some("HDMI-A-1") || control.5 != true || control.6 != "normal" || control.7 != "auto" {
            return Err("display control initial state mismatch".into());
        }
        if self.set_display_control_method(&id, 0, "ddc").await? != 1 || self.set_display_orientation(&id, 0, "portrait").await? != 1 {
            return Err("display control update affected the wrong number of rows".into());
        }
        let updated = self.get_display_control(&id, 0).await?.ok_or("updated display control probe row missing")?;
        if updated.6 != "portrait" || updated.7 != "ddc" {
            return Err("display control update round-trip mismatch".into());
        }
        let (_, last_seen) = self.get_display_assignment_and_last_seen(&id, 0).await?;
        if last_seen != "1970-01-01T00:00:00Z" {
            return Err("display last-seen round-trip mismatch".into());
        }
        let deleted = self.db().await?.execute("DELETE FROM clients WHERE id=$1", &[&id]).await
            .map_err(|error| format!("clean display control probe: {error}"))?;
        if deleted != 1 {
            return Err(format!("expected one deleted display control probe row, got {deleted}"));
        }
        Ok(())
    }


    pub async fn delete_client_history(&self, client_id: &str) -> Result<usize, String> {
        self.db().await?
            .execute("DELETE FROM client_heartbeats WHERE client_id=$1", &[&client_id])
            .await
            .map(|rows| rows as usize)
            .map_err(|error| format!("delete client heartbeat history: {error}"))
    }

    pub async fn count_stale_clients(&self, threshold_secs: i64) -> Result<i64, String> {
        let threshold_secs = threshold_secs.max(0) as f64;
        self.db().await?
            .query_one(
                "SELECT count(*) FROM clients WHERE is_virtual=false AND NULLIF(last_seen,'') IS NOT NULL AND NULLIF(last_seen,'')::timestamptz < now() - ($1::double precision * interval '1 second')",
                &[&threshold_secs],
            )
            .await
            .and_then(|row| row.try_get(0))
            .map_err(|error| format!("count stale clients: {error}"))
    }

    pub async fn stale_client_count_round_trip_probe(&self) -> Result<(), String> {
        let stale_id = format!("__postgres_stale_probe_{}", Uuid::new_v4());
        let fresh_id = format!("__postgres_fresh_probe_{}", Uuid::new_v4());
        let virtual_id = format!("__postgres_virtual_stale_probe_{}", Uuid::new_v4());
        let fresh_time = chrono::Utc::now().to_rfc3339();
        for (id, name, last_seen, is_virtual) in [
            (&stale_id, "Stale probe", "2020-01-01T00:00:00Z".to_string(), false),
            (&fresh_id, "Fresh probe", fresh_time, false),
            (&virtual_id, "Virtual stale probe", "2020-01-01T00:00:00Z".to_string(), true),
        ] {
            self.db().await?
                .execute(
                    "INSERT INTO clients (id,name,address,role,last_seen,is_virtual) VALUES ($1,$2,$3,$4,$5,$6)",
                    &[id, &name, &"127.0.0.1", &"player", &last_seen, &is_virtual],
                )
                .await
                .map_err(|error| format!("create stale-client probe row: {error}"))?;
        }
        if self.count_stale_clients(300).await? != 1 {
            return Err("stale-client count mismatch".into());
        }
        let deleted = self.db().await?
            .execute("DELETE FROM clients WHERE id IN ($1,$2,$3)", &[&stale_id, &fresh_id, &virtual_id])
            .await
            .map_err(|error| format!("clean stale-client probe: {error}"))?;
        if deleted != 3 {
            return Err(format!("expected three stale-client cleanup rows, got {deleted}"));
        }
        Ok(())
    }

    pub async fn list_client_heartbeats(
        &self,
        client_id: &str,
        limit: i64,
    ) -> Result<Vec<(String, Option<f64>, Option<f64>, Option<i64>, Option<i64>, Option<i64>, Option<i64>, Option<i64>)>, String> {
        let limit = limit.clamp(0, 1_000);
        self.db().await?
            .query(
                "SELECT recorded_at, cpu_usage, cpu_temp, memory_used, memory_total, disk_used, disk_total, uptime_seconds FROM client_heartbeats WHERE client_id=$1 ORDER BY recorded_at DESC LIMIT $2",
                &[&client_id, &limit],
            )
            .await
            .and_then(|rows| {
                rows.into_iter()
                    .map(|row| -> PgResult<_> {
                        Ok((
                            row.try_get(0)?, row.try_get(1)?, row.try_get(2)?, row.try_get(3)?, row.try_get(4)?, row.try_get(5)?, row.try_get(6)?, row.try_get(7)?,
                        ))
                    })
                    .collect()
            })
            .map_err(|error| format!("list client heartbeats: {error}"))
    }

    pub async fn delete_client(&self, client_id: &str) -> Result<bool, String> {
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client
            .transaction()
            .await
            .map_err(|error| format!("begin client delete: {error}"))?;
        transaction
            .execute("DELETE FROM client_displays WHERE client_id=$1", &[&client_id])
            .await
            .map_err(|error| format!("delete client displays: {error}"))?;
        transaction
            .execute("DELETE FROM client_commands WHERE client_id=$1", &[&client_id])
            .await
            .map_err(|error| format!("delete client commands: {error}"))?;
        transaction
            .execute("DELETE FROM client_command_cooldowns WHERE client_id=$1", &[&client_id])
            .await
            .map_err(|error| format!("delete client command cooldowns: {error}"))?;
        transaction
            .execute("DELETE FROM client_heartbeats WHERE client_id=$1", &[&client_id])
            .await
            .map_err(|error| format!("delete client heartbeats: {error}"))?;
        transaction
            .execute("DELETE FROM client_addon_status WHERE client_id=$1", &[&client_id])
            .await
            .map_err(|error| format!("delete client addon status: {error}"))?;
        let deleted = transaction
            .execute("DELETE FROM clients WHERE id=$1", &[&client_id])
            .await
            .map_err(|error| format!("delete client: {error}"))?;
        transaction
            .commit()
            .await
            .map_err(|error| format!("commit client delete: {error}"))?;
        Ok(deleted > 0)
    }

    pub async fn delete_virtual_client(&self, client_id: &str) -> Result<bool, String> {
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client
            .transaction()
            .await
            .map_err(|error| format!("begin virtual client delete: {error}"))?;
        let is_virtual = transaction
            .query_opt("SELECT is_virtual FROM clients WHERE id=$1", &[&client_id])
            .await
            .map_err(|error| format!("read virtual client flag: {error}"))?
            .map(|row| row.col::<bool>(0))
            .transpose()?;
        if is_virtual != Some(true) {
            transaction
                .rollback()
                .await
                .map_err(|error| format!("rollback non-virtual client delete: {error}"))?;
            return Ok(false);
        }
        transaction
            .execute("DELETE FROM client_displays WHERE client_id=$1", &[&client_id])
            .await
            .map_err(|error| format!("delete virtual client displays: {error}"))?;
        transaction
            .execute("DELETE FROM client_commands WHERE client_id=$1", &[&client_id])
            .await
            .map_err(|error| format!("delete virtual client commands: {error}"))?;
        transaction
            .execute("DELETE FROM client_command_cooldowns WHERE client_id=$1", &[&client_id])
            .await
            .map_err(|error| format!("delete virtual client command cooldowns: {error}"))?;
        transaction
            .execute("DELETE FROM client_heartbeats WHERE client_id=$1", &[&client_id])
            .await
            .map_err(|error| format!("delete virtual client heartbeats: {error}"))?;
        transaction
            .execute("DELETE FROM client_addon_status WHERE client_id=$1", &[&client_id])
            .await
            .map_err(|error| format!("delete virtual client addon status: {error}"))?;
        let deleted = transaction
            .execute("DELETE FROM clients WHERE id=$1", &[&client_id])
            .await
            .map_err(|error| format!("delete virtual client: {error}"))?;
        transaction
            .commit()
            .await
            .map_err(|error| format!("commit virtual client delete: {error}"))?;
        Ok(deleted > 0)
    }

    pub async fn client_history_lifecycle_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_history_probe_{}", Uuid::new_v4());
        let make_client = |last_seen: &str, cpu: f64| ClientRegistration {
            id: id.clone(), name: "PostgreSQL history probe".into(), address: "127.0.0.1".into(), role: "player".into(),
            version: None, uptime_seconds: Some(1), cpu_usage: Some(cpu), cpu_temp: None, memory_used: Some(10), memory_total: Some(20),
            disk_used: Some(30), disk_total: Some(40), active_layout_id: None, last_seen: last_seen.into(),
            last_command_result: None, last_command_at: None, installer_detected_max_displays: None,
            touch_binding: None, theme: None, max_displays: None,
            client_auth_token_hash: None,
        };
        self.register_client(&make_client("2026-01-01T00:00:00Z", 1.0), &[]).await?;
        self.register_client(&make_client("2026-01-01T00:01:00Z", 2.0), &[]).await?;
        if self.list_client_heartbeats(&id, 1).await?.len() != 1 {
            return Err("heartbeat limit was not applied".into());
        }
        if self.delete_client_history(&id).await? != 2 || !self.list_client_heartbeats(&id, 10).await?.is_empty() {
            return Err("client heartbeat history lifecycle mismatch".into());
        }
        if self.delete_virtual_client(&id).await? {
            return Err("non-virtual client was deleted by virtual delete".into());
        }
        if !self.delete_client(&id).await? || self.client_exists(&id).await? {
            return Err("client deletion lifecycle mismatch".into());
        }
        Ok(())
    }

    pub async fn list_client_displays(
        &self,
        client_id: &str,
    ) -> Result<(bool, Option<String>, Vec<ClientDisplayRecord>), String> {
        let client_row = self
            .db().await?
            .query_opt("SELECT is_virtual, assigned_layout_id FROM clients WHERE id=$1", &[&client_id])
            .await
            .map_err(|error| format!("read client display owner: {error}"))?;
        let (is_virtual, client_layout_id) = client_row
            .map(|row| -> Result<_, String> { Ok((row.col::<bool>(0)?, row.col::<Option<String>>(1)?)) })
            .transpose()?
            .unwrap_or((false, None));
        let rows = self
            .db().await?
            .query(
                "SELECT client_id, display_index, connector, label, width, height, refresh_rate, enabled, assigned_layout_id, active_layout_id, last_seen, last_error, orientation, control_method, display_key, gpu, gpu_driver, drm_device, health, health_since, watchdog_last_recovery, watchdog_static, watchdog_reason FROM client_displays WHERE client_id=$1 ORDER BY display_index ASC LIMIT 4096",
                &[&client_id],
            )
            .await
            .map_err(|error| format!("list client displays: {error}"))?;
        let displays = rows
            .into_iter()
            .map(|row| -> Result<_, String> {
                Ok(ClientDisplayRecord {
                    client_id: row.col(0)?,
                    display_index: row.col::<i32>(1)? as i64,
                    connector: row.col(2)?,
                    label: row.col(3)?,
                    width: row.col::<Option<i32>>(4)?.map(|value| value as i64),
                    height: row.col::<Option<i32>>(5)?.map(|value| value as i64),
                    refresh_rate: row.col::<Option<f64>>(6)?.map(|value| value as f32),
                    enabled: row.col(7)?,
                    assigned_layout_id: row.col::<Option<String>>(8)?.or(client_layout_id.clone()),
                    active_layout_id: row.col(9)?,
                    last_seen: row.col(10)?,
                    last_error: row.col(11)?,
                    orientation: row.col(12)?,
                    control_method: row.col(13)?,
                    display_key: row.col(14)?,
                    gpu: row.col(15)?,
                    gpu_driver: row.col(16)?,
                    drm_device: row.col(17)?,
                    health: row.col(18)?,
                    health_since: row.col(19)?,
                    watchdog_last_recovery: row.col(20)?,
                    watchdog_static: row.col::<Option<bool>>(21)?.unwrap_or(false),
                    watchdog_reason: row.col(22)?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok((is_virtual, client_layout_id, displays))
    }

    pub async fn list_client_display_blacklist(
        &self,
        client_id: &str,
    ) -> Result<Vec<String>, String> {
        self.db().await?
            .query(
                "SELECT display_key FROM client_display_blacklist WHERE client_id=$1 ORDER BY display_key LIMIT 256",
                &[&client_id],
            )
            .await
            .and_then(|rows| rows.into_iter().map(|row| row.try_get(0)).collect())
            .map_err(|error| format!("list client display blacklist: {error}"))
    }

    pub async fn list_client_admin_users(
        &self,
        client_id: &str,
    ) -> Result<Option<(bool, Vec<ClientAdminUser>)>, String> {
        let Some(row) = self
            .db().await?
            .query_opt("SELECT enrolled FROM clients WHERE id=$1", &[&client_id])
            .await
            .map_err(|error| format!("read client enrollment: {error}"))?
        else {
            return Ok(None);
        };
        let enrolled: bool = row.col(0)?;
        let rows = self
            .db().await?
            .query(
                "SELECT username, display_name, role FROM users WHERE active=true AND role IN ('admin','layout-manager') ORDER BY role ASC, username ASC LIMIT 10000",
                &[],
            )
            .await
            .map_err(|error| format!("list client admin users: {error}"))?;
        let users = rows
            .into_iter()
            .map(|row| -> Result<_, String> {
                Ok(ClientAdminUser {
                    username: row.col(0)?,
                    display_name: row.col(1)?,
                    role: row.col(2)?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Some((enrolled, users)))
    }

    pub async fn client_admin_users_round_trip_probe(&self) -> Result<(), String> {
        let client_id = format!("__postgres_admin_client_probe_{}", Uuid::new_v4());
        let user_id = format!("__postgres_admin_user_probe_{}", Uuid::new_v4());
        let username = format!("__postgres_admin_probe_{}", Uuid::new_v4());
        let client = ClientRegistration {
            id: client_id.clone(), name: "PostgreSQL admin probe".into(), address: "127.0.0.1".into(), role: "player".into(),
            version: None, uptime_seconds: None, cpu_usage: None, cpu_temp: None, memory_used: None, memory_total: None,
            disk_used: None, disk_total: None, active_layout_id: None, last_seen: "1970-01-01T00:00:00Z".into(),
            last_command_result: None, last_command_at: None, installer_detected_max_displays: None,
            touch_binding: None, theme: None, max_displays: None,
            client_auth_token_hash: None,
        };
        self.register_client(&client, &[]).await?;
        self.db().await?
            .execute(
                "INSERT INTO users (id, username, display_name, role, password_hash, active, created_at, updated_at) VALUES ($1,$2,$3,$4,$5,true,$6,$6)",
                &[&user_id, &username, &"Probe Admin", &"admin", &"probe-hash", &"2026-01-01T00:00:00Z"],
            )
            .await
            .map_err(|error| format!("create admin user probe: {error}"))?;
        let listing = self.list_client_admin_users(&client_id).await?.ok_or("admin client listing missing")?;
        if listing.0 || listing.1.len() != 1 || listing.1[0].username != username || listing.1[0].role != "admin" {
            return Err("client admin user listing mismatch".into());
        }
        if !self.set_client_enrolled(&client_id).await? || !self.list_client_admin_users(&client_id).await?.ok_or("enrolled admin listing missing")?.0 {
            return Err("client enrollment was not reflected in admin listing".into());
        }
        if self.list_client_admin_users("missing-admin-client").await?.is_some() {
            return Err("missing admin client returned a listing".into());
        }
        let deleted_user = self.db().await?.execute("DELETE FROM users WHERE id=$1", &[&user_id]).await
            .map_err(|error| format!("clean admin user probe: {error}"))?;
        let deleted_client = self.db().await?.execute("DELETE FROM clients WHERE id=$1", &[&client_id]).await
            .map_err(|error| format!("clean admin client probe: {error}"))?;
        if deleted_user != 1 || deleted_client != 1 {
            return Err(format!("admin probe cleanup mismatch: users={deleted_user} clients={deleted_client}"));
        }
        Ok(())
    }


    pub async fn client_display_listing_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_display_listing_probe_{}", Uuid::new_v4());
        let client = ClientRegistration {
            id: id.clone(), name: "PostgreSQL display listing probe".into(), address: "127.0.0.1".into(), role: "player".into(),
            version: None, uptime_seconds: None, cpu_usage: None, cpu_temp: None, memory_used: None, memory_total: None,
            disk_used: None, disk_total: None, active_layout_id: Some("client-layout".into()), last_seen: "1970-01-01T00:00:00Z".into(),
            last_command_result: None, last_command_at: None, installer_detected_max_displays: None,
            touch_binding: None, theme: None, max_displays: None,
            client_auth_token_hash: None,
        };
        self.register_client(&client, &[ClientDisplayRegistration { display_index: 0, connector: Some("HDMI-A-1".into()), label: Some("Probe".into()), width: Some(1920), height: Some(1080), refresh_rate: Some(60.0), enabled: Some(true), last_error: None, display_key: None, gpu: None, gpu_driver: None, drm_device: None }]).await?;
        if !self.set_client_assignment(&id, Some("client-layout")).await? {
            return Err("setting display listing client assignment affected no rows".into());
        }
        let (is_virtual, layout, displays) = self.list_client_displays(&id).await?;
        if is_virtual || layout.as_deref() != Some("client-layout") || displays.len() != 1 || displays[0].display_index != 0 || displays[0].width != Some(1920) || displays[0].refresh_rate != Some(60.0) {
            return Err("client display listing round-trip mismatch".into());
        }
        let unknown = self.list_client_displays("missing-client").await?;
        if unknown.2.len() != 0 || unknown.0 {
            return Err("missing client display listing mismatch".into());
        }
        let deleted = self.db().await?.execute("DELETE FROM clients WHERE id=$1", &[&id]).await
            .map_err(|error| format!("clean display listing probe: {error}"))?;
        if deleted != 1 {
            return Err(format!("expected one deleted display listing probe row, got {deleted}"));
        }
        Ok(())
    }

    async fn persist_client_registration(
        transaction: &tokio_postgres::Transaction<'_>,
        client: &ClientRegistration,
        displays: &[ClientDisplayRegistration],
    ) -> Result<(), String> {
        let version = client.version.as_deref();
        let active_layout_id = client.active_layout_id.as_deref();
        let last_command_result = client.last_command_result.as_deref();
        let last_command_at = client.last_command_at.as_deref();
        let touch_binding = client.touch_binding.as_deref();
        let theme = client.theme.as_deref();
        let client_auth_token_hash = client.client_auth_token_hash.as_deref();
        let installer_detected_max_displays = client
            .installer_detected_max_displays
            .map(|value| value as i32);
        let client_params: [&(dyn ToSql + Sync); 19] = [
            &client.id,
            &client.name,
            &client.address,
            &client.role,
            &version,
            &client.uptime_seconds,
            &client.cpu_usage,
            &client.memory_used,
            &client.memory_total,
            &client.disk_used,
            &client.disk_total,
            &active_layout_id,
            &client.last_seen,
            &last_command_result,
            &last_command_at,
            &installer_detected_max_displays,
            &touch_binding,
            &theme,
            &client_auth_token_hash,
        ];
        transaction
            .execute(
                "INSERT INTO clients (id, name, address, role, version, uptime_seconds, cpu_usage, memory_used, memory_total, disk_used, disk_total, active_layout_id, last_seen, enrolled, last_command_result, last_command_at, installer_detected_max_displays, touch_binding, theme, client_auth_token_hash) VALUES ($1,$2,$3,$4,$5::text,$6,$7,$8,$9,$10,$11,$12::text,$13,false,$14::text,$15::text,$16,$17::text,$18::text,$19::text) ON CONFLICT (id) DO UPDATE SET name=EXCLUDED.name, address=EXCLUDED.address, role=EXCLUDED.role, version=EXCLUDED.version, uptime_seconds=EXCLUDED.uptime_seconds, cpu_usage=EXCLUDED.cpu_usage, memory_used=EXCLUDED.memory_used, memory_total=EXCLUDED.memory_total, disk_used=EXCLUDED.disk_used, disk_total=EXCLUDED.disk_total, active_layout_id=EXCLUDED.active_layout_id, last_seen=EXCLUDED.last_seen, enrolled=clients.enrolled, last_command_result=COALESCE(EXCLUDED.last_command_result, clients.last_command_result), last_command_at=COALESCE(EXCLUDED.last_command_at, clients.last_command_at), installer_detected_max_displays=COALESCE(EXCLUDED.installer_detected_max_displays, clients.installer_detected_max_displays), touch_binding=COALESCE(EXCLUDED.touch_binding, clients.touch_binding), theme=EXCLUDED.theme, client_auth_token_hash=COALESCE(EXCLUDED.client_auth_token_hash, clients.client_auth_token_hash)",
                &client_params,
            )
            .await
            .map_err(|error| format!("register client: {error}"))?;
        if let Some(max_displays) = client.max_displays.map(|value| value as i32) {
            transaction
                .execute(
                    "UPDATE clients SET max_displays=COALESCE(max_displays,$1) WHERE id=$2",
                    &[
                        &max_displays as &(dyn ToSql + Sync),
                        &client.id as &(dyn ToSql + Sync),
                    ],
                )
                .await
                .map_err(|error| format!("preserve client display limit: {error}"))?;
        }
        let heartbeat_params: [&(dyn ToSql + Sync); 9] = [
            &client.id,
            &client.last_seen,
            &client.cpu_usage,
            &client.cpu_temp,
            &client.memory_used,
            &client.memory_total,
            &client.disk_used,
            &client.disk_total,
            &client.uptime_seconds,
        ];
        transaction
            .execute(
                "INSERT INTO client_heartbeats (client_id, recorded_at, cpu_usage, cpu_temp, memory_used, memory_total, disk_used, disk_total, uptime_seconds) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
                &heartbeat_params,
            )
            .await
            .map_err(|error| format!("record client heartbeat: {error}"))?;
        transaction
            .execute(
                "DELETE FROM client_heartbeats WHERE client_id=$1 AND id NOT IN (SELECT id FROM client_heartbeats WHERE client_id=$1 ORDER BY recorded_at DESC LIMIT 200)",
                &[&client.id],
            )
            .await
            .map_err(|error| format!("trim client heartbeats: {error}"))?;
        for display in displays {
            let refresh_rate = display.refresh_rate.map(f64::from);
            let enabled = display.enabled;
            let display_index = display.display_index as i32;
            let width = display.width.map(|value| value as i32);
            let height = display.height.map(|value| value as i32);
            let display_params: [&(dyn ToSql + Sync); 14] = [
                &client.id,
                &display_index,
                &display.connector,
                &display.label,
                &width,
                &height,
                &refresh_rate,
                &enabled,
                &client.last_seen,
                &display.last_error,
                &display.display_key,
                &display.gpu,
                &display.gpu_driver,
                &display.drm_device,
            ];
            transaction
                .execute(
                    "INSERT INTO client_displays (client_id, display_index, connector, label, width, height, refresh_rate, enabled, last_seen, last_error, display_key, gpu, gpu_driver, drm_device) VALUES ($1,$2,$3,$4,$5,$6,$7,COALESCE($8,true),$9,$10,$11::text,$12::text,$13::text,$14::text) ON CONFLICT (client_id, display_index) DO UPDATE SET connector=EXCLUDED.connector, label=EXCLUDED.label, width=COALESCE(EXCLUDED.width,client_displays.width), height=COALESCE(EXCLUDED.height,client_displays.height), refresh_rate=COALESCE(EXCLUDED.refresh_rate,client_displays.refresh_rate), enabled=COALESCE(EXCLUDED.enabled,client_displays.enabled), last_seen=EXCLUDED.last_seen, last_error=EXCLUDED.last_error, display_key=COALESCE(EXCLUDED.display_key,client_displays.display_key), gpu=COALESCE(EXCLUDED.gpu,client_displays.gpu), gpu_driver=COALESCE(EXCLUDED.gpu_driver,client_displays.gpu_driver), drm_device=COALESCE(EXCLUDED.drm_device,client_displays.drm_device)",
                    &display_params,
                )
                .await
                .map_err(|error| format!("register client display: {error}"))?;
        }
        Ok(())
    }

    pub async fn register_client(
        &self,
        client: &ClientRegistration,
        displays: &[ClientDisplayRegistration],
    ) -> Result<(), String> {
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client
            .transaction()
            .await
            .map_err(|error| format!("begin client registration: {error}"))?;
        Self::persist_client_registration(&transaction, client, displays).await?;
        // Commit through the Transaction handle: a raw "COMMIT" leaves the handle thinking it is
        // still open, so its Drop sent a ROLLBACK and PostgreSQL logged "there is no transaction in
        // progress" on every heartbeat.
        transaction
            .commit()
            .await
            .map_err(|error| format!("commit client registration: {error}"))
    }

    /// Persist many buffered heartbeats in one transaction: clients last_seen/metrics,
    /// display upserts, and client_heartbeats history rows.
    pub async fn flush_buffered_heartbeats(
        &self,
        entries: &[(ClientRegistration, Vec<ClientDisplayRegistration>)],
    ) -> Result<(), String> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut transaction_client = self.db().await?;
        let transaction = transaction_client
            .transaction()
            .await
            .map_err(|error| format!("begin heartbeat flush: {error}"))?;
        for (client, displays) in entries {
            Self::persist_client_registration(&transaction, client, displays).await?;
        }
        transaction
            .commit()
            .await
            .map_err(|error| format!("commit heartbeat flush: {error}"))
    }

    pub async fn client_registration_round_trip_probe(&self) -> Result<(), String> {
        let id = format!("__postgres_client_probe_{}", Uuid::new_v4());
        let client = ClientRegistration {
            id: id.clone(),
            name: "PostgreSQL client probe".into(),
            address: "127.0.0.1".into(),
            role: "player".into(),
            version: Some("probe".into()),
            uptime_seconds: Some(42),
            cpu_usage: Some(12.5),
            cpu_temp: None,
            memory_used: Some(100),
            memory_total: Some(200),
            disk_used: Some(300),
            disk_total: Some(400),
            active_layout_id: None,
            last_seen: "1970-01-01T00:00:00Z".into(),
            last_command_result: None,
            last_command_at: Some("1970-01-01T00:00:00Z".into()),
            installer_detected_max_displays: Some(2),
            touch_binding: None,
            theme: Some("dark".into()),
            max_displays: Some(2),
            client_auth_token_hash: None,
        };
        let display = ClientDisplayRegistration {
            display_index: 0,
            connector: Some("HDMI-A-1".into()),
            label: Some("Probe display".into()),
            width: Some(1920),
            height: Some(1080),
            refresh_rate: Some(60.0),
            enabled: Some(true),
            last_error: None,
            display_key: None,
            gpu: None,
            gpu_driver: None,
            drm_device: None,
        };
        self.register_client(&client, &[display]).await?;
        let row = self
            .db().await?
            .query_one(
                "SELECT c.name, c.enrolled, c.max_displays, (SELECT count(*) FROM client_heartbeats WHERE client_id=c.id), (SELECT count(*) FROM client_displays WHERE client_id=c.id) FROM clients c WHERE c.id=$1",
                &[&id],
            )
            .await
            .map_err(|error| format!("read client registration probe: {error}"))?;
        let name: String = row.col(0)?;
        let enrolled: bool = row.col(1)?;
        let max_displays: Option<i32> = row.col(2)?;
        let heartbeat_count: i64 = row.col(3)?;
        let display_count: i64 = row.col(4)?;
        if name != client.name || enrolled || max_displays != Some(2) || heartbeat_count != 1 || display_count != 1 {
            return Err("client registration round-trip mismatch".into());
        }
        let deleted = self
            .db().await?
            .execute("DELETE FROM clients WHERE id=$1", &[&id])
            .await
            .map_err(|error| format!("clean client registration probe: {error}"))?;
        if deleted != 1 {
            return Err(format!("expected one deleted client probe row, got {deleted}"));
        }
        Ok(())
    }

    pub async fn backup_round_trip_probe(&self) -> Result<(), String> {
        let generated_name = format!("PostgreSQL generated backup {}", Uuid::new_v4());
        self.create_backup(&generated_name, "/var/tmp/generated-postgres-probe.tar.gz", 42).await?;
        let generated = self.list_backups().await?.into_iter().find(|item| item.name == generated_name).ok_or("generated backup missing")?;
        if generated.size_bytes != 42 || self.get_backup_file_path(&generated.id).await? != "/var/tmp/generated-postgres-probe.tar.gz" {
            return Err("generated backup round-trip mismatch".into());
        }
        if self.delete_backup(&generated.id).await? != 1 { return Err("generated backup cleanup mismatch".into()); }
        let id = format!("__postgres_probe_{}", Uuid::new_v4());
        let backup = Backup {
            id: id.clone(),
            name: "PostgreSQL probe".into(),
            created_at: "1970-01-01T00:00:00Z".into(),
            file_path: "/var/tmp/postgres-probe.tar.gz".into(),
            size_bytes: 1,
            consistency_mode: None,
            consistent_read_only: None,
        };
        self.insert_backup(&backup).await?;
        let path = self.get_backup_file_path(&id).await?;
        if path != backup.file_path {
            return Err("backup path round-trip mismatch".into());
        }
        let deleted = self.delete_backup(&id).await?;
        if deleted != 1 {
            return Err(format!("expected one deleted probe row, got {deleted}"));
        }
        Ok(())
    }
}

/// Ordered schema migrations this binary knows how to apply.
pub fn schema_migrations() -> &'static [(&'static str, &'static str)] {
    &[
        ("0001_initial", INITIAL_SCHEMA),
        ("0002_runtime_columns", RUNTIME_COLUMNS_MIGRATION),
        ("0003_addon_storage", ADDON_STORAGE_MIGRATION),
        ("0004_schedule_display_settings", DISPLAY_SETTINGS_MIGRATION),
        ("0005_schedule_end_action", SCHEDULE_END_ACTION_MIGRATION),
        ("0006_schedule_day_windows", SCHEDULE_DAY_WINDOWS_MIGRATION),
        ("0007_client_heartbeat_cpu_temp", CLIENT_HEARTBEAT_CPU_TEMP_MIGRATION),
        ("0008_client_display_blacklist", CLIENT_DISPLAY_BLACKLIST_MIGRATION),
        ("0009_interactive_data", INTERACTIVE_DATA_MIGRATION),
        // 0010-0013, 0015 and 0016 created the tables of the built-in e-sign add-on, removed in
        // 0.1.20. They stay in the ledger unchanged (see LEGACY_ESIGN_MIGRATIONS below).
        ("0010_esign", ESIGN_MIGRATION),
        ("0011_esign_drafts", ESIGN_DRAFTS_MIGRATION),
        ("0012_esign_template_drafts", ESIGN_TEMPLATE_DRAFTS_MIGRATION),
        ("0013_esign_phase2", ESIGN_PHASE2_MIGRATION),
        ("0014_layout_destinations", crate::interactive_data::DESTINATIONS_SQL),
        ("0015_esign_signer_email_lower", SIGNER_EMAIL_LOWER_INDEX_MIGRATION),
        ("0016_esign_pdf_files", ESIGN_PDF_FILES_MIGRATION),
        ("0017_google_directory", GOOGLE_DIRECTORY_MIGRATION),
        ("0018_open_entries", OPEN_ENTRIES_MIGRATION),
        ("0019_interactive_theme", INTERACTIVE_THEME_MIGRATION),
        ("0020_directory_tables", DIRECTORY_TABLES_MIGRATION),
        ("0021_record_sort", RECORD_SORT_MIGRATION),
        ("0022_data_table_deletion_grace", DATA_TABLE_DELETION_GRACE_MIGRATION),
        ("0023_data_reporting", DATA_REPORTING_MIGRATION),
        ("0024_label_sizes", LABEL_SIZES_MIGRATION),
        ("0025_printers", PRINTERS_MIGRATION),
        ("0026_label_templates", LABEL_TEMPLATES_MIGRATION),
        ("0027_print_triggers_jobs", PRINT_TRIGGERS_JOBS_MIGRATION),
        ("0028_page_templates", PAGE_TEMPLATES_MIGRATION),
        ("0029_media_objects", MEDIA_OBJECTS_MIGRATION),
        ("0030_client_addon_status", CLIENT_ADDON_STATUS_MIGRATION),
        ("0031_server_runtime_state", SERVER_RUNTIME_STATE_MIGRATION),
        ("0032_client_site_tags", CLIENT_SITE_TAGS_MIGRATION),
        ("0033_client_command_history", CLIENT_COMMAND_HISTORY_MIGRATION),
        ("0034_content_expiry", CONTENT_EXPIRY_MIGRATION),
        ("0035_client_display_health", CLIENT_DISPLAY_HEALTH_MIGRATION),
        ("0036_client_diagnostics_bundles", CLIENT_DIAGNOSTICS_BUNDLES_MIGRATION),
        ("0037_client_update_rings", CLIENT_UPDATE_RINGS_MIGRATION),
        ("0038_client_update_results", CLIENT_UPDATE_RESULTS_MIGRATION),
        ("0039_client_prefetch_status", CLIENT_PREFETCH_STATUS_MIGRATION),
        ("0040_emergency_alerts", EMERGENCY_ALERTS_MIGRATION),
        ("0041_emergency_webhooks", EMERGENCY_WEBHOOKS_MIGRATION),
        ("0042_user_scopes", USER_SCOPES_MIGRATION),
        ("0043_layout_approvals", LAYOUT_APPROVALS_MIGRATION),
        ("0044_emergency_cap_feeds", EMERGENCY_CAP_FEEDS_MIGRATION),
        ("0045_hall_pass", HALL_PASS_MIGRATION),
        ("0046_camera_widget_rtsp", CAMERA_WIDGET_RTSP_MIGRATION),
        ("0047_show_emergency_page", SHOW_EMERGENCY_PAGE_MIGRATION),
        ("0048_line_widget_to_shape", LINE_WIDGET_TO_SHAPE_MIGRATION),
        ("0049_repair_converted_line_color", REPAIR_CONVERTED_LINE_COLOR_MIGRATION),
        ("0050_news_widget_to_embed_rss", NEWS_WIDGET_TO_EMBED_RSS_MIGRATION),
        ("0051_data_table_display_only", DATA_TABLE_DISPLAY_ONLY_MIGRATION),
        ("0052_printer_kind", PRINTER_KIND_MIGRATION),
        ("0053_page_sheet_sizes", PAGE_SHEET_SIZES_MIGRATION),
        ("0054_printer_capabilities", PRINTER_CAPABILITIES_MIGRATION),
        ("0055_standard_print_jobs", STANDARD_PRINT_JOBS_MIGRATION),
        ("0056_printer_color_toggle", PRINTER_COLOR_TOGGLE_MIGRATION),
    ]
}

/// Migration IDs this binary can apply, in ledger order.
pub fn known_schema_migration_ids() -> Vec<&'static str> {
    schema_migrations().iter().map(|(version, _)| *version).collect()
}

pub async fn apply_initial_schema() -> Result<(), String> {
    apply_initial_schema_at(&configured_database_url()?).await
}

/// Create or upgrade the schema in the database at `url`.
pub async fn apply_initial_schema_at(url: &str) -> Result<(), String> {
    let mut client = connect_url(url).await?;
    client
        .batch_execute("CREATE TABLE IF NOT EXISTS schema_migrations (version text PRIMARY KEY, applied_at timestamptz NOT NULL DEFAULT now())")
        .await
        .map_err(|error| format!("PostgreSQL migration ledger failed: {error}"))?;
    let transaction = client
        .transaction()
        .await
        .map_err(|error| format!("begin PostgreSQL migrations: {error}"))?;
    transaction
        .query_one("SELECT pg_advisory_xact_lock(hashtextextended('screentra.schema_migrations', 0))", &[])
        .await
        .map_err(|error| format!("lock PostgreSQL migrations: {error}"))?;
    for (version, sql) in schema_migrations() {
        let version = *version;
        let sql = *sql;
        let applied = transaction
            .query_opt("SELECT 1 FROM schema_migrations WHERE version=$1", &[&version])
            .await
            .map_err(|error| format!("read migration {version}: {error}"))?
            .is_some();
        if applied {
            continue;
        }
        transaction
            .batch_execute(sql)
            .await
            .map_err(|error| format!("PostgreSQL migration {version} failed: {error}"))?;
        transaction
            .execute("INSERT INTO schema_migrations (version) VALUES ($1) ON CONFLICT (version) DO NOTHING", &[&version])
            .await
            .map_err(|error| format!("record migration {version}: {error}"))?;
    }
    transaction
        .commit()
        .await
        .map_err(|error| format!("commit PostgreSQL migrations: {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{database_url_from, describe_database_url, persisted_layout_id};

    #[test]
    fn database_description_hides_credentials() {
        assert_eq!(
            describe_database_url("host=/var/run/postgresql dbname=screentra_cast user=board password=secret"),
            "PostgreSQL screentra_cast on /var/run/postgresql"
        );
        let described = describe_database_url("postgres://board:secret@db.example:6543/screentra");
        assert_eq!(described, "PostgreSQL screentra on db.example:6543");
        assert!(!described.contains("secret") && !describe_database_url("garbage=").contains("secret"));
    }

    #[test]
    fn only_non_loopback_tcp_hosts_count_as_remote() {
        let remote = |url: &str| super::remote_tcp_hosts(&url.parse().unwrap());
        assert!(remote("host=/var/run/postgresql dbname=x").is_empty());
        assert!(remote("host=localhost dbname=x").is_empty());
        assert!(remote("postgres://u@127.0.0.1/x").is_empty());
        assert!(remote("host=::1 dbname=x").is_empty());
        assert_eq!(remote("postgres://u@db.example:6543/x"), vec!["db.example".to_string()]);
        assert_eq!(remote("host=10.0.0.5 dbname=x"), vec!["10.0.0.5".to_string()]);
    }

    #[test]
    fn database_url_requires_a_nonempty_value() {
        assert!(database_url_from(None).is_err());
        assert!(database_url_from(Some("   ".into())).is_err());
        assert_eq!(
            database_url_from(Some("postgresql://example.invalid/db".into())).unwrap(),
            "postgresql://example.invalid/db"
        );
    }

    #[test]
    fn empty_postgres_schedule_layout_id_is_persisted_as_null() {
        assert_eq!(persisted_layout_id(""), None);
        assert_eq!(persisted_layout_id("layout-1"), Some("layout-1"));
    }

    #[test]
    fn virtual_client_delete_includes_heartbeat_cleanup() {
        let source = include_str!("postgres.rs");
        let start = source
            .find("pub async fn delete_virtual_client")
            .expect("virtual-client deletion method should exist");
        let end = source[start..]
            .find("pub async fn client_history_lifecycle_round_trip_probe")
            .map(|offset| start + offset)
            .expect("virtual-client deletion method should have a following boundary");
        let method = &source[start..end];
        assert!(
            method.contains("DELETE FROM client_heartbeats"),
            "virtual-client deletion must remove heartbeat history"
        );
    }

}

#[cfg(test)]
#[path = "postgres_repository_tests.rs"]
mod repository_tests;

pub type RegisteredClientTuple = (
    String, String, String, String, Option<String>, Option<i64>, Option<f32>, Option<i64>, Option<i64>,
    Option<i64>, Option<i64>, Option<String>, Option<String>, String, i64, Option<String>, Option<String>,
    Option<i64>, Option<i64>, Option<String>, Option<String>, i64, Option<String>, Option<String>,
);

fn registered_client_tuple(row: &tokio_postgres::Row) -> PgResult<RegisteredClientTuple> {
    Ok((
        row.try_get(0)?,
        row.try_get(1)?,
        row.try_get(2)?,
        row.try_get(3)?,
        row.try_get(4)?,
        row.try_get(5)?,
        row.try_get::<_, Option<f64>>(6)?.map(|value| value as f32),
        row.try_get(7)?,
        row.try_get(8)?,
        row.try_get(9)?,
        row.try_get(10)?,
        row.try_get(11)?,
        row.try_get(12)?,
        row.try_get(13)?,
        if row.try_get::<_, bool>(14)? { 1 } else { 0 },
        row.try_get(15)?,
        row.try_get(16)?,
        row.try_get::<_, Option<i32>>(17)?.map(|value| value as i64),
        row.try_get::<_, Option<i32>>(18)?.map(|value| value as i64),
        row.try_get(19)?,
        row.try_get(20)?,
        if row.try_get::<_, bool>(21)? { 1 } else { 0 },
        row.try_get(22)?,
        row.try_get(23)?,
    ))
}
