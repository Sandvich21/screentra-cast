//! Plain records shared by the PostgreSQL repository (`crate::postgres`) and the API layer.
//!
//! This module used to hold the SQLite `Database` backend as well; that backend was removed
//! (PostgreSQL is the only supported database), and only these backend-neutral types remain.

#[derive(Debug, Clone)]
pub struct UserRecord {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub role: String,
    pub active: bool,
    pub created_at: String,
    pub updated_at: String,
    pub last_login_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ClientRegistration {
    pub id: String,
    pub name: String,
    pub address: String,
    pub role: String,
    pub version: Option<String>,
    pub uptime_seconds: Option<i64>,
    pub cpu_usage: Option<f64>,
    pub cpu_temp: Option<f64>,
    pub memory_used: Option<i64>,
    pub memory_total: Option<i64>,
    pub disk_used: Option<i64>,
    pub disk_total: Option<i64>,
    pub active_layout_id: Option<String>,
    pub last_seen: String,
    pub last_command_result: Option<String>,
    pub last_command_at: Option<String>,
    pub installer_detected_max_displays: Option<i64>,
    pub touch_binding: Option<String>,
    pub theme: Option<String>,
    pub max_displays: Option<i64>,
    /// SHA-256 of the player credential. The raw credential never enters the
    /// repository or database.
    pub client_auth_token_hash: Option<String>,
}

/// `display_key`, `gpu`, `gpu_driver` and `drm_device` are sent by players but not yet
/// written by the PostgreSQL `register_client` (only the removed SQLite code stored them).
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct ClientDisplayRegistration {
    pub display_index: i64,
    pub connector: Option<String>,
    pub label: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub refresh_rate: Option<f32>,
    pub enabled: Option<bool>,
    pub last_error: Option<String>,
    pub display_key: Option<String>,
    pub gpu: Option<String>,
    pub gpu_driver: Option<String>,
    pub drm_device: Option<String>,
}
#[derive(Debug, Clone)]
pub struct ClientAdminUser {
    pub username: String,
    pub display_name: String,
    pub role: String,
}

#[derive(Debug, Clone)]
pub struct ClientDisplayRecord {
    pub client_id: String,
    pub display_index: i64,
    pub connector: Option<String>,
    pub label: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub refresh_rate: Option<f32>,
    pub enabled: bool,
    pub assigned_layout_id: Option<String>,
    pub active_layout_id: Option<String>,
    pub last_seen: String,
    pub last_error: Option<String>,
    pub orientation: String,
    pub control_method: String,
    pub display_key: Option<String>,
    pub gpu: Option<String>,
    pub gpu_driver: Option<String>,
    pub drm_device: Option<String>,
}
