//! Admin-defined data tables for interactive layouts.
//!
//! A table is metadata (`data_tables`, `data_fields`, `data_table_versions`)
//! and every submission is one JSON record in `data_records`, keyed by the
//! immutable field keys. No SQL is ever built from user input: identifiers are
//! fixed in this file and every value is a bound parameter. Statements are written
//! with `?N` placeholders (rewritten to `$N` for PostgreSQL) over TEXT and BIGINT columns.
//!
//! Versioning: every schema change writes a full field list to
//! `data_table_versions`. Publishing a layout pins the bound table's schema
//! version into the revision snapshot (`data_capture`), and each record stores
//! the layout revision it came from plus the schema version taken from that
//! pin, never from the client.

use crate::api::ClientRepository;
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

pub(crate) mod access;
pub(crate) mod display;
pub(crate) mod lookup;
pub(crate) mod reporting;
pub(crate) mod row_filter;

// ── Defaults for the open questions (change here) ────────────────────────────
/// Q4: the client IP is not stored on new records.
pub const STORE_CLIENT_ADDRESS: bool = false;
/// Q3: no retention limit unless a table sets one (purge job is "Next").
pub const DEFAULT_RETENTION_DAYS: Option<i64> = None;
/// Q6: only published revisions write data (drafts and previews never do).
pub const REQUIRE_PUBLISHED_REVISION: bool = true;
/// Shared tables support audited record editing, regardless of original kind.
pub const RECORDS_EDITABLE: bool = true;
/// Legacy `/api/interactive/submit` stays open for old players (Q10: enforcement
/// can be switched on with SIGNAGE_LEGACY_SUBMIT_REQUIRE_CAPABILITY=1).
pub fn legacy_submit_requires_capability() -> bool {
    std::env::var("SIGNAGE_LEGACY_SUBMIT_REQUIRE_CAPABILITY").map(|v| v == "1").unwrap_or(false)
}

pub const FIELD_TYPES: &[&str] = &[
    "text", "long_text", "integer", "number", "bool", "date", "datetime", "email", "phone", "select", "multiselect",
    "directory_person",
];
const MAX_FIELDS: usize = 200;
const MAX_LABEL_LEN: usize = 120;
const MAX_TEXT_LEN: usize = 500;
const MAX_LONG_TEXT_LEN: usize = 4000;
const MAX_OPTIONS: usize = 100;
const MAX_OPTION_LEN: usize = 120;
const MAX_EXTRAS: usize = 64;
const MAX_EXTRA_VALUE_BYTES: usize = 4096;
pub const MAX_SUBMIT_BODY_BYTES: usize = 64 * 1024;
const MAX_PAGE: i64 = 500;
const MAX_EXPORT_ROWS: i64 = 100_000;
const LEGACY_BATCH: i64 = 2000;
const LEGACY_SETTLE_SECONDS: i64 = 60;

// ── Storage primitives ──────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub enum DVal {
    Int(Option<i64>),
    Text(Option<String>),
}

impl DVal {
    pub fn t(value: impl Into<String>) -> Self { Self::Text(Some(value.into())) }
    pub fn ot(value: Option<&str>) -> Self { Self::Text(value.map(str::to_string)) }
    pub fn i(value: i64) -> Self { Self::Int(Some(value)) }
    pub fn oi(value: Option<i64>) -> Self { Self::Int(value) }

    pub fn int(&self) -> Option<i64> {
        match self {
            Self::Int(v) => *v,
            Self::Text(Some(s)) => s.parse().ok(),
            Self::Text(None) => None,
        }
    }
    pub fn text(&self) -> Option<String> {
        match self {
            Self::Text(v) => v.clone(),
            Self::Int(v) => v.map(|n| n.to_string()),
        }
    }
    pub fn s(&self) -> String { self.text().unwrap_or_default() }

    pub fn to_postgres(&self) -> Box<dyn tokio_postgres::types::ToSql + Sync + Send> {
        match self {
            Self::Int(v) => Box::new(*v),
            Self::Text(v) => Box::new(v.clone()),
        }
    }
    pub fn row_from_postgres(row: &tokio_postgres::Row) -> Vec<Self> {
        use tokio_postgres::types::Type;
        row.columns()
            .iter()
            .enumerate()
            .map(|(index, column)| match *column.type_() {
                Type::INT8 => Self::Int(row.try_get::<_, Option<i64>>(index).ok().flatten()),
                Type::INT4 => Self::Int(row.try_get::<_, Option<i32>>(index).ok().flatten().map(i64::from)),
                Type::INT2 => Self::Int(row.try_get::<_, Option<i16>>(index).ok().flatten().map(i64::from)),
                // widgets.x/y/w/h and other geometry columns are double precision.
                // Reading them as TEXT fails, which previously turned every value into None.
                Type::FLOAT8 => Self::Text(row.try_get::<_, Option<f64>>(index).ok().flatten().map(|v| v.to_string())),
                Type::FLOAT4 => Self::Text(row.try_get::<_, Option<f32>>(index).ok().flatten().map(|v| v.to_string())),
                _ => Self::Text(row.try_get::<_, Option<String>>(index).ok().flatten()),
            })
            .collect()
    }
}

#[derive(Clone, Debug)]
pub struct DStmt {
    pub sql: String,
    pub params: Vec<DVal>,
    pub expect_rows: bool,
}

pub(crate) fn st(sql: &str, params: Vec<DVal>) -> DStmt { DStmt { sql: sql.to_string(), params, expect_rows: false } }
pub(crate) fn st_expect(sql: &str, params: Vec<DVal>) -> DStmt { DStmt { sql: sql.to_string(), params, expect_rows: true } }

#[derive(Debug)]
pub enum TxError {
    Expectation(usize),
    Other(String),
}

/// `?1` → `$1`. SQL in this module never contains `?` inside literals.
pub fn to_postgres_placeholders(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let bytes: Vec<char> = sql.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == '?' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            out.push('$');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    out
}

pub(crate) const DESTINATIONS_SQL: &str = include_str!("../migrations/postgres/0014_layout_destinations.sql");

/// Publish-time error for a layout that sends to an e-signature form while the bridge is off.
pub(crate) const ESIGN_OFF: &str = "E-signature: the E-sign bridge add-on is off (System > Add-ons), so this layout cannot send entries to a form. Turn it on and pair it with an e-sign server, or remove the E-signature destination.";
/// Answer for a submission to a revision published for the built-in e-sign add-on, which was removed in 0.1.20.
pub(crate) const BUILTIN_ESIGN_REMOVED: &str = "This layout was published for the built-in E-signatures add-on, which was removed in Screentra Cast 0.1.20. Turn on the E-sign bridge and publish the layout again.";

pub(crate) async fn q(repo: &ClientRepository, sql: &str, params: &[DVal]) -> Result<Vec<Vec<DVal>>, String> {
    match repo {
        ClientRepository::Postgres(store) => store.data_query(sql, params).await,
    }
}
pub(crate) async fn x(repo: &ClientRepository, sql: &str, params: &[DVal]) -> Result<u64, String> {
    match repo {
        ClientRepository::Postgres(store) => store.data_exec(sql, params).await,
    }
}
pub(crate) async fn tx(repo: &ClientRepository, statements: &[DStmt]) -> Result<Vec<u64>, TxError> {
    match repo {
        ClientRepository::Postgres(store) => store.data_tx(statements).await,
    }
}

// ── Model ────────────────────────────────────────────────────────────────────

fn empty_object() -> Value { json!({}) }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FieldSpec {
    pub id: String,
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub field_type: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub unique: bool,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default = "empty_object")]
    pub config: Value,
    #[serde(default)]
    pub pii: bool,
    #[serde(default)]
    pub position: i64,
    #[serde(default)]
    pub added_in_version: i64,
    #[serde(default)]
    pub hidden_in_version: Option<i64>,
}

impl FieldSpec {
    pub fn visible(&self) -> bool { self.hidden_in_version.is_none() }
    fn options(&self) -> Vec<String> {
        self.config
            .get("options")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    }
    fn max_len(&self) -> usize {
        let hard = if self.field_type == "long_text" { MAX_LONG_TEXT_LEN } else { MAX_TEXT_LEN };
        self.config.get("max_len").and_then(Value::as_u64).map(|n| (n as usize).min(hard)).unwrap_or(hard)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct TableRow {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub schema_version: i64,
    pub retention_days: Option<i64>,
    pub pii_level: String,
    pub consent_text: Option<String>,
    pub consent_version: i64,
    pub source: String,
    pub template_id: Option<String>,
    pub archived_at: Option<String>,
    pub deletion_requested_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub created_by: Option<String>,
    /// Compatibility field: persisted legacy kinds are exposed as the shared model.
    pub kind: String,
    pub key_field_id: Option<String>,
    /// Reporting history retention, independent of record `retention_days`.
    /// `0` keeps events until an admin clears them; otherwise `1..=3650` days.
    pub report_retention_days: i64,
    /// When false (default), admin edits on the Data Tables page are not counted.
    pub report_include_admin: bool,
}

const TABLE_COLUMNS: &str = "id, slug, name, description, schema_version, retention_days, pii_level, consent_text, consent_version, source, template_id, archived_at, deletion_requested_at, created_at, updated_at, created_by, kind, key_field_id, report_retention_days, report_include_admin";
const FIELD_COLUMNS: &str = "id, field_key, label, field_type, required, is_unique, default_json, config_json, pii, position, added_in_version, hidden_in_version";
pub(crate) const RECORD_COLUMNS: &str = "id, table_id, schema_version, layout_id, layout_revision, values_json, extras_json, client_id, client_address, session_id, consent_version, collected_at, received_at, source, verified, legacy_ids, deleted_at";

fn table_from_row(r: &[DVal]) -> TableRow {
    TableRow {
        id: r[0].s(),
        slug: r[1].s(),
        name: r[2].s(),
        description: r[3].text(),
        schema_version: r[4].int().unwrap_or(1),
        retention_days: r[5].int(),
        pii_level: r[6].s(),
        consent_text: r[7].text(),
        consent_version: r[8].int().unwrap_or(0),
        source: r[9].s(),
        template_id: r[10].text(),
        archived_at: r[11].text(),
        deletion_requested_at: r[12].text(),
        created_at: r[13].s(),
        updated_at: r[14].s(),
        created_by: r[15].text(),
        // Preserve one runtime type while old SQLite/Postgres rows may still
        // carry either legacy kind value in storage.
        kind: directory::KIND_DIRECTORY.into(),
        key_field_id: r.get(17).and_then(|v| v.text()).filter(|s| !s.is_empty()),
        report_retention_days: r.get(18).and_then(|v| v.int()).unwrap_or(90),
        report_include_admin: r.get(19).and_then(|v| v.int()).unwrap_or(0) != 0,
    }
}

fn field_from_row(r: &[DVal]) -> FieldSpec {
    FieldSpec {
        id: r[0].s(),
        key: r[1].s(),
        label: r[2].s(),
        field_type: r[3].s(),
        required: r[4].int().unwrap_or(0) != 0,
        unique: r[5].int().unwrap_or(0) != 0,
        default: r[6].text().and_then(|s| serde_json::from_str(&s).ok()),
        config: r[7].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(empty_object),
        pii: r[8].int().unwrap_or(0) != 0,
        position: r[9].int().unwrap_or(0),
        added_in_version: r[10].int().unwrap_or(1),
        hidden_in_version: r[11].int(),
    }
}

pub(crate) fn record_from_row(r: &[DVal]) -> Value {
    let values: Value = r[5].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(empty_object);
    let extras: Value = r[6].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(empty_object);
    json!({
        "id": r[0].s(),
        "table_id": r[1].s(),
        "schema_version": r[2].int(),
        "layout_id": r[3].text(),
        "layout_revision": r[4].int(),
        "values": values,
        "extras": extras,
        "client_id": r[7].text(),
        "client_address": r[8].text(),
        "session_id": r[9].text(),
        "consent_version": r[10].int(),
        "collected_at": r[11].s(),
        "received_at": r[12].s(),
        "source": r[13].s(),
        "verified": r[14].int().unwrap_or(0) != 0,
        "legacy_ids": r[15].text(),
        "deleted_at": r[16].text(),
    })
}

// ── Pure logic: keys, validation, inference, conversion, diff, CSV ──────────

/// Storage keys: ^[a-z][a-z0-9_]{0,62}$
pub fn valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && key.len() <= 63
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub fn sanitize_key(label: &str) -> String {
    let mut out = String::new();
    let mut last_us = false;
    for c in label.trim().chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_us = false;
        } else if !last_us && !out.is_empty() {
            out.push('_');
            last_us = true;
        }
    }
    let mut out = out.trim_end_matches('_').to_string();
    if out.is_empty() || !out.starts_with(|c: char| c.is_ascii_lowercase()) {
        out = format!("f_{out}");
    }
    out.truncate(56);
    out.trim_end_matches('_').to_string()
}

pub fn unique_key(base: &str, taken: &[String]) -> String {
    let base = if valid_key(base) { base.to_string() } else { sanitize_key(base) };
    if !taken.iter().any(|k| k == &base) {
        return base;
    }
    (2..10_000).map(|n| format!("{base}_{n}")).find(|k| !taken.iter().any(|t| t == k)).unwrap_or_else(|| format!("f_{}", Uuid::new_v4().simple()))
}

fn clean_label(label: &str) -> Result<String, String> {
    let label = label.trim();
    if label.is_empty() || label.len() > MAX_LABEL_LEN || label.chars().any(char::is_control) {
        return Err(format!("Field label must be 1-{MAX_LABEL_LEN} printable characters"));
    }
    Ok(label.to_string())
}

/// Normalise a field definition coming from the admin UI.
pub fn clean_field_config(field_type: &str, config: &Value) -> Result<Value, String> {
    if !FIELD_TYPES.contains(&field_type) {
        return Err(format!("Unknown field type '{field_type}'"));
    }
    let mut out = Map::new();
    if let Some(obj) = config.as_object() {
        if matches!(field_type, "select" | "multiselect") {
            let mut options: Vec<String> = Vec::new();
            for item in obj.get("options").and_then(Value::as_array).cloned().unwrap_or_default() {
                let Some(s) = item.as_str() else { continue };
                let s = s.trim();
                if s.is_empty() || s.len() > MAX_OPTION_LEN || s.chars().any(char::is_control) || options.iter().any(|o| o == s) {
                    continue;
                }
                options.push(s.to_string());
            }
            if options.len() > MAX_OPTIONS {
                return Err(format!("At most {MAX_OPTIONS} options"));
            }
            out.insert("options".into(), json!(options));
        }
        for key in ["min", "max"] {
            if matches!(field_type, "integer" | "number") {
                if let Some(n) = obj.get(key).and_then(Value::as_f64).filter(|n| n.is_finite()) {
                    out.insert(key.into(), json!(n));
                }
            }
        }
        if matches!(field_type, "text" | "long_text") {
            if let Some(n) = obj.get("max_len").and_then(Value::as_u64) {
                let hard = if field_type == "long_text" { MAX_LONG_TEXT_LEN } else { MAX_TEXT_LEN } as u64;
                out.insert("max_len".into(), json!(n.clamp(1, hard)));
            }
        }
        if matches!(field_type, "text" | "long_text" | "email") {
            let fill = obj.get("fill_from").and_then(Value::as_str).unwrap_or("none");
            if matches!(fill, "email" | "department") {
                out.insert("fill_from".into(), json!(fill));
            }
        }
        if field_type == "directory_person" {
            out.insert("include_email".into(), json!(obj.get("include_email").and_then(Value::as_bool).unwrap_or(false)));
            let sources = obj.get("sources").and_then(Value::as_str).unwrap_or("directory");
            out.insert("sources".into(), json!(if matches!(sources, "open" | "both") { sources } else { "directory" }));
            out.insert("close_open".into(), json!(obj.get("close_open").and_then(Value::as_bool).unwrap_or(true)));
            if let Some(id) = obj.get("open_table_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                if id.len() > 64 || id.chars().any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
                    return Err("The linked form id is not valid".into());
                }
                out.insert("open_table_id".into(), json!(id));
            }
            if let Some(key) = obj.get("open_name_key").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                if !valid_key(key) {
                    return Err("The sign-in name field key must be a lowercase storage key".into());
                }
                out.insert("open_name_key".into(), json!(key));
            }
            for key in ["department", "org_unit"] {
                if let Some(s) = obj.get(key).and_then(Value::as_str) {
                    let s = s.trim();
                    let max = if key == "org_unit" { 400 } else { 200 };
                    if s.is_empty() { continue; }
                    if s.chars().count() > max || s.chars().any(char::is_control) {
                        return Err(format!("The {key} filter must be printable and at most {max} characters"));
                    }
                    out.insert(key.into(), json!(s));
                }
            }
            let min = obj.get("min_chars").and_then(Value::as_u64).unwrap_or(2).clamp(2, 3);
            out.insert("min_chars".into(), json!(min));
            directory::merge_lookup_config(obj, &mut out);
        }
        if obj.get("reporting").and_then(Value::as_bool) == Some(true) {
            out.insert("reporting".into(), json!(true));
        }
    } else if field_type == "directory_person" {
        out.insert("include_email".into(), json!(false));
        out.insert("sources".into(), json!("directory"));
        out.insert("close_open".into(), json!(true));
        out.insert("min_chars".into(), json!(2));
    }
    Ok(Value::Object(out))
}

/// Keep `config.reporting` when a field edit or conversion omits the flag.
pub fn keep_reporting_flag(cleaned: &mut Value, previous: &Value, incoming: Option<&Value>) {
    let incoming_set = incoming.and_then(|value| value.get("reporting")).is_some();
    let enabled = if incoming_set {
        incoming.and_then(|value| value.get("reporting")).and_then(Value::as_bool).unwrap_or(false)
    } else {
        previous.get("reporting").and_then(Value::as_bool).unwrap_or(false)
    };
    if let Some(obj) = cleaned.as_object_mut() {
        if enabled {
            obj.insert("reporting".into(), json!(true));
        } else {
            obj.remove("reporting");
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct FieldError {
    pub key: String,
    pub label: String,
    pub message: String,
}

pub(crate) fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

fn as_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Validate and normalise one value. `Ok(Value::Null)` means "empty".
pub fn validate_value(field: &FieldSpec, value: &Value) -> Result<Value, String> {
    if is_blank(value) {
        return Ok(Value::Null);
    }
    match field.field_type.as_str() {
        "text" | "long_text" => {
            // A directory search box may submit {name, email}. The column stores the display name.
            let value = match value {
                Value::Object(map) => map.get("name").map(|name| json!(name)).unwrap_or_else(|| Value::Object(map.clone())),
                other => other.clone(),
            };
            let s = as_text(&value).ok_or("Expected text")?;
            let s = if field.field_type == "text" { s.trim().to_string() } else { s.trim_end().to_string() };
            let allow_newlines = field.field_type == "long_text";
            if s.chars().any(|c| c.is_control() && !(allow_newlines && (c == '\n' || c == '\t' || c == '\r'))) {
                return Err("Contains control characters".into());
            }
            if s.chars().count() > field.max_len() {
                return Err(format!("At most {} characters", field.max_len()));
            }
            Ok(json!(s))
        }
        "integer" => {
            let n = match value {
                Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9.0e15).map(|f| f as i64)),
                Value::String(s) => s.trim().parse::<i64>().ok(),
                _ => None,
            }
            .ok_or("Expected a whole number")?;
            check_range(field, n as f64)?;
            Ok(json!(n))
        }
        "number" => {
            let n = match value {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.trim().parse::<f64>().ok(),
                _ => None,
            }
            .filter(|f| f.is_finite())
            .ok_or("Expected a number")?;
            check_range(field, n)?;
            Ok(json!(n))
        }
        "bool" => match value {
            Value::Bool(b) => Ok(json!(b)),
            Value::Number(n) if n.as_i64() == Some(0) || n.as_i64() == Some(1) => Ok(json!(n.as_i64() == Some(1))),
            Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "yes" | "y" | "1" | "on" | "checked" => Ok(json!(true)),
                "false" | "no" | "n" | "0" | "off" => Ok(json!(false)),
                _ => Err("Expected yes or no".into()),
            },
            _ => Err("Expected yes or no".into()),
        },
        "date" => {
            let s = as_text(value).ok_or("Expected a date")?;
            let s = s.trim();
            let d = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .or_else(|_| chrono::DateTime::parse_from_rfc3339(s).map(|d| d.date_naive()))
                .map_err(|_| "Expected a date (YYYY-MM-DD)".to_string())?;
            Ok(json!(d.format("%Y-%m-%d").to_string()))
        }
        "datetime" => {
            let s = as_text(value).ok_or("Expected a date and time")?;
            let d = chrono::DateTime::parse_from_rfc3339(s.trim()).map_err(|_| "Expected a date and time".to_string())?;
            Ok(json!(d.with_timezone(&Utc).to_rfc3339()))
        }
        "email" => {
            let s = as_text(value).ok_or("Expected an email address")?.trim().to_string();
            let ok = s.len() <= 254
                && !s.chars().any(|c| c.is_whitespace() || c.is_control())
                && s.matches('@').count() == 1
                && {
                    let (local, domain) = s.split_once('@').unwrap_or(("", ""));
                    !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
                };
            if !ok {
                return Err("Expected an email address".into());
            }
            Ok(json!(s))
        }
        "phone" => {
            let s = as_text(value).ok_or("Expected a phone number")?.trim().to_string();
            let digits = s.chars().filter(char::is_ascii_digit).count();
            if !(5..=20).contains(&digits) || !s.chars().all(|c| c.is_ascii_digit() || " +-().".contains(c)) {
                return Err("Expected a phone number".into());
            }
            Ok(json!(s))
        }
        "select" => {
            let s = as_text(value).ok_or("Expected one option")?.trim().to_string();
            let options = field.options();
            if !options.is_empty() && !options.iter().any(|o| o == &s) {
                return Err("Not one of the options".into());
            }
            if s.len() > MAX_OPTION_LEN * 4 || s.chars().any(char::is_control) {
                return Err("Option is too long".into());
            }
            Ok(json!(s))
        }
        "multiselect" => {
            let items: Vec<String> = match value {
                Value::Array(a) => a.iter().map(|v| as_text(v).ok_or("Expected a list of options")).collect::<Result<_, _>>()?,
                Value::String(s) => s.split(['\n', ';']).map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect(),
                _ => return Err("Expected a list of options".into()),
            };
            let options = field.options();
            let mut out: Vec<String> = Vec::new();
            for item in items {
                let item = item.trim().to_string();
                if item.is_empty() || out.contains(&item) {
                    continue;
                }
                if !options.is_empty() && !options.contains(&item) {
                    return Err(format!("'{item}' is not one of the options"));
                }
                if item.len() > MAX_OPTION_LEN * 4 || item.chars().any(char::is_control) {
                    return Err("Option is too long".into());
                }
                out.push(item);
            }
            if out.len() > MAX_OPTIONS {
                return Err("Too many options selected".into());
            }
            if out.is_empty() {
                return Ok(Value::Null);
            }
            Ok(json!(out))
        }
        "directory_person" => {
            let (name, email) = match value {
                Value::String(s) => (s.clone(), None),
                Value::Object(m) => {
                    let name = m.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                    let email = m.get("email").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                    (name, email)
                }
                _ => return Err("Pick a name from the directory".into()),
            };
            let name = name.trim().to_string();
            if name.is_empty() || name.chars().count() > 200 || name.chars().any(char::is_control) {
                return Err("Pick a name from the directory".into());
            }
            if let Some(email) = email.as_deref() {
                if email.len() > 254 || email.chars().any(|c| c.is_whitespace() || c.is_control()) || email.matches('@').count() != 1 {
                    return Err("That email address is not valid".into());
                }
            }
            let include_email = field.config.get("include_email").and_then(Value::as_bool).unwrap_or(false);
            if include_email {
                let email = email.ok_or("Pick a person from the list so the email is included")?;
                Ok(json!({"name": name, "email": email}))
            } else {
                Ok(json!(name))
            }
        }
        other => Err(format!("Unknown field type {other}")),
    }
}

fn check_range(field: &FieldSpec, n: f64) -> Result<(), String> {
    if let Some(min) = field.config.get("min").and_then(Value::as_f64) {
        if n < min {
            return Err(format!("Must be at least {min}"));
        }
    }
    if let Some(max) = field.config.get("max").and_then(Value::as_f64) {
        if n > max {
            return Err(format!("Must be at most {max}"));
        }
    }
    Ok(())
}

fn clean_extra_key(key: &str) -> Option<String> {
    let key = key.trim();
    if key.is_empty() || key.len() > 64 || key.chars().any(char::is_control) {
        return None;
    }
    Some(key.to_string())
}

/// Validate a submitted record against the fields of a schema version.
/// Returns the clean values (by field key) and the unmatched extras.
pub fn validate_record(fields: &[FieldSpec], values: &Map<String, Value>) -> Result<(Map<String, Value>, Map<String, Value>), Vec<FieldError>> {
    let mut clean = Map::new();
    let mut errors = Vec::new();
    for field in fields.iter().filter(|f| f.visible()) {
        let raw = values.get(&field.key).cloned().unwrap_or(Value::Null);
        let raw = if is_blank(&raw) { field.default.clone().unwrap_or(Value::Null) } else { raw };
        match validate_value(field, &raw) {
            Ok(Value::Null) if field.required => errors.push(FieldError { key: field.key.clone(), label: field.label.clone(), message: "Required".into() }),
            Ok(Value::Null) => {}
            // A required yes/no field is a consent or confirmation box: it must be ticked.
            Ok(Value::Bool(false)) if field.required && field.field_type == "bool" => errors.push(FieldError { key: field.key.clone(), label: field.label.clone(), message: "Must be checked".into() }),
            Ok(v) => {
                clean.insert(field.key.clone(), v);
            }
            Err(message) => errors.push(FieldError { key: field.key.clone(), label: field.label.clone(), message }),
        }
    }
    let mut extras = Map::new();
    for (key, value) in values {
        if fields.iter().any(|f| f.visible() && &f.key == key) || is_blank(value) {
            continue;
        }
        let Some(key) = clean_extra_key(key) else { continue };
        if extras.len() >= MAX_EXTRAS {
            break;
        }
        let size = serde_json::to_string(value).map(|s| s.len()).unwrap_or(usize::MAX);
        if size > MAX_EXTRA_VALUE_BYTES {
            errors.push(FieldError { key: key.clone(), label: key.clone(), message: "Value is too large".into() });
            continue;
        }
        extras.insert(key, value.clone());
    }
    if errors.is_empty() { Ok((clean, extras)) } else { Err(errors) }
}

/// Directory fields are matched against the synced staff list before the usual checks.
pub(crate) async fn check_submitted(repo: &ClientRepository, fields: &[FieldSpec], values: &Map<String, Value>) -> Result<(Map<String, Value>, Map<String, Value>), Vec<FieldError>> {
    let resolved = crate::google_directory::resolve_directory_fields(repo, fields, values).await?;
    validate_record(fields, &resolved)
}

/// Infer a field type from sample values (for "New data" and legacy fields).
pub fn infer_type(samples: &[Value]) -> (String, Value) {
    let present: Vec<&Value> = samples.iter().filter(|v| !is_blank(v)).collect();
    if present.is_empty() {
        return ("text".into(), json!({}));
    }
    let all = |pred: &dyn Fn(&Value) -> bool| present.iter().all(|v| pred(v));
    let probe = |t: &str| FieldSpec { id: String::new(), key: String::new(), label: String::new(), field_type: t.into(), required: false, unique: false, default: None, config: json!({}), pii: false, position: 0, added_in_version: 1, hidden_in_version: None };
    if all(&|v| v.is_boolean()) {
        return ("bool".into(), json!({}));
    }
    if all(&|v| v.is_array()) {
        let mut options: Vec<String> = Vec::new();
        for v in &present {
            for item in v.as_array().into_iter().flatten().filter_map(as_text) {
                if !options.contains(&item) && options.len() < MAX_OPTIONS {
                    options.push(item);
                }
            }
        }
        return ("multiselect".into(), json!({ "options": options }));
    }
    for t in ["integer", "number", "date", "datetime", "email"] {
        if all(&|v| validate_value(&probe(t), v).is_ok() && !v.is_boolean()) {
            if t == "date" && !all(&|v| v.as_str().is_some_and(|s| s.trim().len() == 10)) {
                continue;
            }
            return (t.into(), json!({}));
        }
    }
    if all(&|v| v.as_str().is_some_and(|s| s.chars().filter(char::is_ascii_digit).count() >= 7) && validate_value(&probe("phone"), v).is_ok()) {
        return ("phone".into(), json!({}));
    }
    let texts: Vec<String> = present.iter().filter_map(|v| as_text(v)).collect();
    if texts.iter().any(|s| s.contains('\n') || s.chars().count() > 200) {
        return ("long_text".into(), json!({}));
    }
    let mut distinct: Vec<String> = Vec::new();
    for s in &texts {
        if !distinct.contains(s) {
            distinct.push(s.clone());
        }
    }
    if distinct.len() <= 12 && texts.len() >= distinct.len() * 2 && distinct.iter().all(|s| s.len() <= MAX_OPTION_LEN) {
        return ("select".into(), json!({ "options": distinct }));
    }
    ("text".into(), json!({}))
}

/// Convert a stored value to a new field type (used by the type-change preview).
pub fn convert_value(value: &Value, target: &FieldSpec) -> Result<Value, String> {
    if is_blank(value) {
        return Ok(Value::Null);
    }
    let coerced = match (target.field_type.as_str(), value) {
        ("text" | "long_text", Value::Array(items)) => json!(items.iter().filter_map(as_text).collect::<Vec<_>>().join("; ")),
        ("text" | "long_text", Value::Bool(b)) => json!(if *b { "Yes" } else { "No" }),
        ("multiselect", Value::String(s)) => json!(s.split(['\n', ';', ',']).map(str::trim).filter(|p| !p.is_empty()).collect::<Vec<_>>()),
        _ => value.clone(),
    };
    validate_value(target, &coerced)
}

/// Field-level diff between two schema versions.
pub fn diff_fields(old: &[FieldSpec], new: &[FieldSpec]) -> Vec<Value> {
    let mut changes = Vec::new();
    for field in new {
        match old.iter().find(|f| f.id == field.id) {
            None => changes.push(json!({"op": "add", "field_id": field.id, "key": field.key, "label": field.label, "type": field.field_type})),
            Some(prev) => {
                if prev.visible() && !field.visible() {
                    changes.push(json!({"op": "hide", "field_id": field.id, "label": field.label}));
                }
                if !prev.visible() && field.visible() {
                    changes.push(json!({"op": "restore", "field_id": field.id, "label": field.label}));
                }
                if prev.label != field.label {
                    changes.push(json!({"op": "rename", "field_id": field.id, "from": prev.label, "to": field.label}));
                }
                let mut settings = Vec::new();
                if prev.required != field.required { settings.push("required"); }
                if prev.unique != field.unique { settings.push("unique"); }
                if prev.pii != field.pii { settings.push("pii"); }
                if prev.default != field.default { settings.push("default"); }
                if prev.config != field.config { settings.push("validation"); }
                if prev.position != field.position { settings.push("position"); }
                if !settings.is_empty() {
                    changes.push(json!({"op": "config", "field_id": field.id, "label": field.label, "settings": settings}));
                }
            }
        }
    }
    for field in old {
        if !new.iter().any(|f| f.id == field.id) {
            changes.push(json!({"op": "remove", "field_id": field.id, "label": field.label}));
        }
    }
    changes
}

/// CSV cell that a spreadsheet will not run as a formula.
pub fn csv_cell(raw: &str) -> String {
    let guarded = if raw.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{raw}") } else { raw.to_string() };
    if guarded.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", guarded.replace('"', "\"\""))
    } else {
        guarded
    }
}

/// Display text of a stored value for CSV export.
pub fn value_to_cell(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => (if *b { "Yes" } else { "No" }).to_string(),
        Some(Value::String(s)) => csv_cell(s),
        Some(Value::Array(items)) => csv_cell(&items.iter().filter_map(as_text).collect::<Vec<_>>().join("; ")),
        Some(Value::Object(map)) => {
            let name = map.get("name").and_then(Value::as_str).unwrap_or("");
            let email = map.get("email").and_then(Value::as_str).filter(|s| !s.is_empty());
            if name.is_empty() { csv_cell(&Value::Object(map.clone()).to_string()) }
            else if let Some(email) = email { csv_cell(&format!("{name} <{email}>")) }
            else { csv_cell(name) }
        }
    }
}

pub(crate) fn unique_hash(value: &Value) -> String {
    let text = match value {
        Value::String(s) => s.trim().to_lowercase(),
        other => other.to_string(),
    };
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn valid_record_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok() && id.len() == 36
}

// ── Templates ───────────────────────────────────────────────────────────────

pub fn templates() -> Value {
    json!([
        {"id": "visitor-sign-in", "name": "Visitor sign-in", "description": "Front-desk visitor log with host and consent.", "pii_level": "personal", "fields": [
            {"label": "Full name", "type": "text", "required": true, "pii": true},
            {"label": "Company", "type": "text"},
            {"label": "Email", "type": "email", "pii": true},
            {"label": "Phone", "type": "phone", "pii": true},
            {"label": "Visiting", "type": "text", "required": true},
            {"label": "Purpose", "type": "select", "config": {"options": ["Meeting", "Delivery", "Interview", "Maintenance", "Other"]}},
            {"label": "I agree to the visitor policy", "type": "bool", "required": true}
        ]},
        {"id": "contact", "name": "Contact request", "description": "Collect a name, contact details and a message.", "pii_level": "personal", "fields": [
            {"label": "Name", "type": "text", "required": true, "pii": true},
            {"label": "Email", "type": "email", "required": true, "pii": true},
            {"label": "Phone", "type": "phone", "pii": true},
            {"label": "Topic", "type": "select", "config": {"options": ["Sales", "Support", "Partnership", "Other"]}},
            {"label": "Message", "type": "long_text", "required": true},
            {"label": "OK to contact me", "type": "bool"}
        ]},
        {"id": "survey", "name": "Quick survey", "description": "Satisfaction rating, highlights and comments.", "pii_level": "none", "fields": [
            {"label": "How satisfied are you?", "type": "select", "required": true, "config": {"options": ["Very satisfied", "Satisfied", "Neutral", "Dissatisfied", "Very dissatisfied"]}},
            {"label": "What did you like?", "type": "multiselect", "config": {"options": ["Staff", "Speed", "Price", "Quality", "Location"]}},
            {"label": "Would you recommend us?", "type": "bool"},
            {"label": "Comments", "type": "long_text"}
        ]},
        {"id": "staff-sign-out", "name": "Staff sign-out", "description": "Directory search box: pick a name from the Google Workspace directory instead of typing it.", "pii_level": "personal", "fields": [
            {"label": "Name", "type": "directory_person", "required": true, "pii": true, "config": {"include_email": false, "min_chars": 2}},
            {"label": "Note", "type": "text"}
        ]},
        {"id": "event-check-in", "name": "Event check-in", "description": "Attendee check-in with ticket number and session.", "pii_level": "personal", "fields": [
            {"label": "Ticket number", "type": "text", "required": true, "unique": true},
            {"label": "Attendee name", "type": "text", "required": true, "pii": true},
            {"label": "Email", "type": "email", "pii": true},
            {"label": "Session", "type": "select", "config": {"options": ["Morning", "Afternoon", "Evening"]}},
            {"label": "Guests", "type": "integer", "config": {"min": 0, "max": 10}}
        ]}
    ])
}

// ── Repository operations ───────────────────────────────────────────────────

pub(crate) fn now() -> String { Utc::now().to_rfc3339() }

pub(crate) async fn load_table(repo: &ClientRepository, id: &str) -> Result<Option<TableRow>, String> {
    let rows = q(repo, &format!("SELECT {TABLE_COLUMNS} FROM data_tables WHERE id = ?1"), &[DVal::t(id)]).await?;
    Ok(rows.first().map(|r| table_from_row(r)))
}

pub(crate) async fn load_fields(repo: &ClientRepository, table_id: &str) -> Result<Vec<FieldSpec>, String> {
    let rows = q(repo, &format!("SELECT {FIELD_COLUMNS} FROM data_fields WHERE table_id = ?1 ORDER BY position, field_key"), &[DVal::t(table_id)]).await?;
    Ok(rows.iter().map(|r| field_from_row(r)).collect())
}

pub(crate) async fn version_fields(repo: &ClientRepository, table_id: &str, version: i64) -> Result<Option<Vec<FieldSpec>>, String> {
    let rows = q(repo, "SELECT fields_json FROM data_table_versions WHERE table_id = ?1 AND version = ?2", &[DVal::t(table_id), DVal::i(version)]).await?;
    Ok(rows.first().and_then(|r| r[0].text()).and_then(|s| serde_json::from_str(&s).ok()))
}

pub(crate) fn audit_stmt(actor: Option<&str>, action: &str, table_id: Option<&str>, target: Option<&str>, detail: &Value) -> DStmt {
    st(
        "INSERT INTO data_audit (id, at, actor, action, table_id, target, detail_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        vec![DVal::t(Uuid::new_v4().to_string()), DVal::t(now()), DVal::ot(actor), DVal::t(action), DVal::ot(table_id), DVal::ot(target), DVal::t(detail.to_string())],
    )
}

fn field_insert_stmt(table_id: &str, f: &FieldSpec) -> DStmt {
    st(
        "INSERT INTO data_fields (id, table_id, field_key, label, field_type, required, is_unique, default_json, config_json, pii, position, added_in_version, hidden_in_version) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        vec![
            DVal::t(&f.id), DVal::t(table_id), DVal::t(&f.key), DVal::t(&f.label), DVal::t(&f.field_type),
            DVal::i(f.required as i64), DVal::i(f.unique as i64), DVal::ot(f.default.as_ref().map(|d| d.to_string()).as_deref()),
            DVal::t(f.config.to_string()), DVal::i(f.pii as i64), DVal::i(f.position), DVal::i(f.added_in_version), DVal::oi(f.hidden_in_version),
        ],
    )
}

/// A field definition submitted by the admin UI or a template.
#[derive(Clone, Debug, Deserialize, Default)]
pub struct FieldInput {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default, rename = "type")]
    pub field_type: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub required: Option<bool>,
    #[serde(default)]
    pub unique: Option<bool>,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub config: Option<Value>,
    #[serde(default)]
    pub pii: Option<bool>,
    #[serde(default)]
    pub position: Option<i64>,
}

pub fn build_field(input: &FieldInput, taken: &[String], version: i64, position: i64) -> Result<FieldSpec, String> {
    let label = clean_label(input.label.as_deref().unwrap_or(""))?;
    let field_type = input.field_type.clone().unwrap_or_else(|| "text".into());
    let config = clean_field_config(&field_type, input.config.as_ref().unwrap_or(&json!({})))?;
    let key = unique_key(&input.key.clone().map(|k| sanitize_key(&k)).unwrap_or_else(|| sanitize_key(&label)), taken);
    let mut field = FieldSpec {
        id: Uuid::new_v4().to_string(),
        key,
        label,
        field_type: field_type.clone(),
        required: input.required.unwrap_or(false),
        unique: input.unique.unwrap_or(false),
        default: None,
        config,
        pii: input.pii.unwrap_or(field_type == "directory_person"),
        position,
        added_in_version: version,
        hidden_in_version: None,
    };
    if let Some(default) = input.default.as_ref().filter(|d| !is_blank(d)) {
        field.default = Some(validate_value(&field, default).map_err(|e| format!("Default for '{}': {e}", field.label))?);
    }
    Ok(field)
}

#[derive(Debug)]
pub enum OpError {
    NotFound(String),
    Invalid(String),
    Conflict(String),
    Forbidden(String),
    Internal(String),
}

impl std::fmt::Display for OpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpError::NotFound(m) | OpError::Invalid(m) | OpError::Conflict(m) | OpError::Forbidden(m) | OpError::Internal(m) => f.write_str(m),
        }
    }
}

impl From<String> for OpError {
    fn from(value: String) -> Self { OpError::Internal(value) }
}

impl IntoResponse for OpError {
    fn into_response(self) -> Response {
        let (code, msg) = match self {
            OpError::NotFound(m) => (StatusCode::NOT_FOUND, m),
            OpError::Invalid(m) => (StatusCode::BAD_REQUEST, m),
            OpError::Conflict(m) => (StatusCode::CONFLICT, m),
            OpError::Forbidden(m) => (StatusCode::FORBIDDEN, m),
            OpError::Internal(m) => {
                log::error!("interactive data: {m}");
                (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_string())
            }
        };
        (code, Json(json!({ "error": msg }))).into_response()
    }
}

pub(crate) fn tx_err(error: TxError, what: &str) -> OpError {
    match error {
        TxError::Expectation(_) => OpError::Conflict(format!("{what} changed meanwhile; reload and try again")),
        TxError::Other(m) => OpError::Internal(m),
    }
}

async fn slug_for(repo: &ClientRepository, name: &str) -> Result<String, String> {
    let base = sanitize_key(name).replace('_', "-");
    let rows = q(repo, "SELECT slug FROM data_tables", &[]).await?;
    let taken: Vec<String> = rows.iter().map(|r| r[0].s()).collect();
    Ok(unique_key(&base.replace('-', "_"), &taken.iter().map(|s| s.replace('-', "_")).collect::<Vec<_>>()).replace('_', "-"))
}

pub(crate) struct NewTable<'a> {
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub fields: Vec<FieldInput>,
    pub source: &'a str,
    pub template_id: Option<&'a str>,
    pub pii_level: Option<&'a str>,
    pub slug: Option<String>,
    pub id: Option<String>,
    /// Legacy input accepted for compatibility; all new tables use the shared model.
    pub kind: &'a str,
    /// Optional field key for this table's unique key column.
    pub key_field: Option<&'a str>,
}

pub(crate) async fn create_table(repo: &ClientRepository, spec: NewTable<'_>, actor: Option<&str>) -> Result<(TableRow, Vec<FieldSpec>), OpError> {
    let name = spec.name.trim();
    if name.is_empty() || name.len() > 120 || name.chars().any(char::is_control) {
        return Err(OpError::Invalid("Table name must be 1-120 printable characters".into()));
    }
    if spec.fields.len() > MAX_FIELDS {
        return Err(OpError::Invalid(format!("At most {MAX_FIELDS} fields")));
    }
    let mut fields: Vec<FieldSpec> = Vec::new();
    for (index, input) in spec.fields.iter().enumerate() {
        let taken: Vec<String> = fields.iter().map(|f| f.key.clone()).collect();
        fields.push(build_field(input, &taken, 1, index as i64).map_err(OpError::Invalid)?);
    }
    let kind = directory::normalize_kind(spec.kind).map_err(OpError::Invalid)?;
    let mut key_field_id: Option<String> = None;
    if kind == directory::KIND_DIRECTORY {
        if let Some(key) = spec.key_field.map(str::trim).filter(|s| !s.is_empty()) {
            let field = fields.iter_mut().find(|f| f.key == key || f.id == key).ok_or_else(|| OpError::Invalid("The key column is not on this table".into()))?;
            field.unique = true;
            key_field_id = Some(field.id.clone());
        }
    }
    let id = spec.id.clone().unwrap_or_else(|| Uuid::new_v4().to_string());
    let slug = match spec.slug.clone() {
        Some(s) => s,
        None => slug_for(repo, name).await?,
    };
    let at = now();
    let pii_level = spec.pii_level.unwrap_or(if fields.iter().any(|f| f.pii) { "personal" } else { "none" });
    let mut statements = vec![st(
        "INSERT INTO data_tables (id, slug, name, description, schema_version, retention_days, pii_level, consent_text, consent_version, source, template_id, addon_id, archived_at, created_at, updated_at, created_by, kind, key_field_id) VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, NULL, 0, ?7, ?8, NULL, NULL, ?9, ?9, ?10, ?11, ?12)",
        vec![DVal::t(&id), DVal::t(&slug), DVal::t(name), DVal::ot(spec.description), DVal::oi(DEFAULT_RETENTION_DAYS), DVal::t(pii_level), DVal::t(spec.source), DVal::ot(spec.template_id), DVal::t(&at), DVal::ot(actor), DVal::t(kind), DVal::ot(key_field_id.as_deref())],
    )];
    for f in &fields {
        statements.push(field_insert_stmt(&id, f));
    }
    let changes: Vec<Value> = fields.iter().map(|f| json!({"op": "add", "field_id": f.id, "key": f.key, "label": f.label, "type": f.field_type})).collect();
    statements.push(st(
        "INSERT INTO data_table_versions (table_id, version, fields_json, change_json, created_at, created_by) VALUES (?1, 1, ?2, ?3, ?4, ?5)",
        vec![DVal::t(&id), DVal::t(serde_json::to_string(&fields).unwrap_or_default()), DVal::t(json!(changes).to_string()), DVal::t(&at), DVal::ot(actor)],
    ));
    statements.push(audit_stmt(actor, "table.create", Some(&id), Some(name), &json!({"source": spec.source, "template": spec.template_id, "fields": fields.len(), "kind": kind})));
    tx(repo, &statements).await.map_err(|e| tx_err(e, "Table"))?;
    let table = load_table(repo, &id).await?.ok_or_else(|| OpError::Internal("table vanished".into()))?;
    Ok((table, fields))
}

/// Write a new schema version (full field list) atomically, guarded by the
/// version the caller read (optimistic lock).
pub(crate) async fn commit_schema(repo: &ClientRepository, table: &TableRow, old: &[FieldSpec], new_fields: Vec<FieldSpec>, action: &str, actor: Option<&str>, extra: Vec<DStmt>) -> Result<i64, OpError> {
    let changes = diff_fields(old, &new_fields);
    if changes.is_empty() && extra.is_empty() {
        return Ok(table.schema_version);
    }
    let version = table.schema_version + 1;
    let at = now();
    let mut statements = vec![st_expect(
        "UPDATE data_tables SET schema_version = ?1, updated_at = ?2 WHERE id = ?3 AND schema_version = ?4",
        vec![DVal::i(version), DVal::t(&at), DVal::t(&table.id), DVal::i(table.schema_version)],
    )];
    statements.push(st("DELETE FROM data_fields WHERE table_id = ?1", vec![DVal::t(&table.id)]));
    for f in &new_fields {
        statements.push(field_insert_stmt(&table.id, f));
    }
    statements.push(st(
        "INSERT INTO data_table_versions (table_id, version, fields_json, change_json, created_at, created_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        vec![DVal::t(&table.id), DVal::i(version), DVal::t(serde_json::to_string(&new_fields).unwrap_or_default()), DVal::t(json!(changes).to_string()), DVal::t(&at), DVal::ot(actor)],
    ));
    statements.extend(extra);
    statements.push(audit_stmt(actor, action, Some(&table.id), None, &json!({"version": version, "changes": changes})));
    tx(repo, &statements).await.map_err(|e| tx_err(e, "Table schema"))?;
    Ok(version)
}

// ── Layout binding, publish pin, used-by ────────────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct LayoutBinding {
    #[serde(default)]
    pub table_id: Option<String>,
    #[serde(default)]
    pub thank_you_message: Option<String>,
    #[serde(default)]
    pub thank_you_seconds: Option<i64>,
    #[serde(default)]
    pub idle_seconds: Option<i64>,
    #[serde(default)]
    pub consent_text: Option<String>,
    /// Send submissions to an e-sign form instead of a data table (the
    /// E-signatures add-on). Exclusive with `table_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esign: Option<crate::esign_bridge::EsignBinding>,
    /// Where submissions go: any of `data`, `esign`, `google`. `None` on a
    /// binding saved before destinations existed (see [`LayoutBinding::effective_destinations`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destinations: Option<Vec<String>>,
    /// The editor's "Send to more than one destination" checkbox.
    #[serde(default)]
    pub multi: bool,
    /// Google apps destination (append a row to a Google Sheet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google: Option<crate::destinations::GoogleBinding>,
    /// `None` adds a row, which is what every layout saved before this did.
    /// `Some` updates one directory row instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_update: Option<RowUpdate>,
}

/// A kiosk submit that changes the directory row whose match column equals one widget's value.
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct RowUpdate {
    /// `insert` (ignored) or `update`.
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub match_key: String,
    #[serde(default)]
    pub match_widget_id: String,
    /// `refuse` or `overwrite`.
    #[serde(default)]
    pub on_occupied: String,
    /// When refusing, this column must be empty. A checkout uses the name column.
    #[serde(default)]
    pub guard_key: String,
    #[serde(default)]
    pub clear_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_table_id: Option<String>,
    /// Optional column that receives the submit time.
    #[serde(default)]
    pub stamp_key: String,
    /// Fixed column values written on every successful row update, such as
    /// `checked_out = true` on laptop sign-out. Empty on layouts saved before
    /// this field existed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set_values: BTreeMap<String, Value>,
}

impl LayoutBinding {
    /// Destinations in their fixed order (the first is the primary one: the
    /// published capture and the widgets' `data_field_id` follow it).
    pub fn effective_destinations(&self) -> Vec<String> {
        match &self.destinations {
            Some(d) => crate::destinations::order(d),
            None if self.esign.is_some() => vec!["esign".into()],
            None => vec!["data".into()],
        }
    }

    pub fn has(&self, dest: &str) -> bool { self.effective_destinations().iter().any(|d| d == dest) }

    fn clean(mut self) -> Result<Self, String> {
        match self.destinations.take() {
            None => {
                // An older editor: one destination, an e-sign form or a table.
                if self.esign.is_some() { self.table_id = None; }
            }
            Some(list) => {
                let list = crate::destinations::order(&list);
                if list.is_empty() { return Err("Choose where the data goes".into()); }
                if !self.multi && list.len() > 1 { return Err("Tick \"Send to more than one destination\" to choose several".into()); }
                if !list.iter().any(|d| d == "data") { self.table_id = None; }
                if !list.iter().any(|d| d == "esign") { self.esign = None; }
                if list.iter().any(|d| d == "esign") && self.esign.is_none() { return Err("Pick the e-signature form".into()); }
                if !list.iter().any(|d| d == "google") { self.google = None; }
                if let Some(g) = self.google.take() { self.google = Some(g.clean()?); }
                self.destinations = Some(list);
            }
        }
        for text in [&mut self.thank_you_message, &mut self.consent_text] {
            if let Some(t) = text.as_ref() {
                let t = t.trim().to_string();
                if t.len() > 500 || t.chars().any(|c| c.is_control() && c != '\n') {
                    return Err("Message is too long or contains control characters".into());
                }
                *text = if t.is_empty() { None } else { Some(t) };
            }
        }
        self.thank_you_seconds = self.thank_you_seconds.map(|s| s.clamp(1, 60));
        self.idle_seconds = self.idle_seconds.map(|s| s.clamp(0, 3600));
        self.row_update = match self.row_update.take() {
            Some(update) => update.clean()?,
            None => None,
        };
        Ok(self)
    }
}

impl RowUpdate {
    fn sanitize_insert(mut self) -> Self {
        self.match_key = self.match_key.trim().to_string();
        if !self.match_key.is_empty() && !valid_key(&self.match_key) {
            self.match_key.clear();
        }
        let widget = self.match_widget_id.trim().to_string();
        if widget.len() > 64 || widget.chars().any(char::is_control) {
            self.match_widget_id.clear();
        } else {
            self.match_widget_id = widget;
        }
        self.on_occupied = if self.on_occupied.trim() == "overwrite" { "overwrite".into() } else { "refuse".into() };
        self.guard_key = self.guard_key.trim().to_string();
        if !self.guard_key.is_empty() && !valid_key(&self.guard_key) {
            self.guard_key.clear();
        }
        self.stamp_key = self.stamp_key.trim().to_string();
        if !self.stamp_key.is_empty() && !valid_key(&self.stamp_key) {
            self.stamp_key.clear();
        }
        let mut clear = Vec::new();
        for key in self.clear_keys.drain(..) {
            if valid_key(&key) && !clear.contains(&key) && clear.len() < 40 {
                clear.push(key);
            }
        }
        self.clear_keys = clear;
        self.sanitize_set_values();
        if let Some(id) = self.log_table_id.take().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            if id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                self.log_table_id = Some(id);
            }
        }
        self.mode = "insert".into();
        self
    }

    fn sanitize_set_values(&mut self) {
        let match_key = self.match_key.clone();
        let mut kept = BTreeMap::new();
        for (key, value) in std::mem::take(&mut self.set_values) {
            let key = key.trim().to_string();
            if !valid_key(&key) || key == match_key || kept.len() >= 40 {
                continue;
            }
            if set_value_too_large(&value) {
                continue;
            }
            kept.insert(key, value);
        }
        self.set_values = kept;
    }

    fn clean(mut self) -> Result<Option<Self>, String> {
        let mode = self.mode.trim().to_string();
        if mode.is_empty() {
            return Ok(None);
        }
        if mode == "insert" {
            // Keep the hidden update settings so the editor can restore them
            // after New submission → Save → Update the matching row. Runtime
            // still ignores anything whose mode is not `update`.
            return Ok(Some(self.sanitize_insert()));
        }
        if mode != "update" {
            return Err("Submit mode must be add a new row or update the matching row".into());
        }
        if !valid_key(&self.match_key) {
            return Err("Choose the column to match".into());
        }
        let widget = self.match_widget_id.trim().to_string();
        if widget.is_empty() || widget.len() > 64 || widget.chars().any(char::is_control) {
            return Err("Choose the widget whose value is matched".into());
        }
        self.match_widget_id = widget;
        self.on_occupied = if self.on_occupied.trim() == "overwrite" { "overwrite".into() } else { "refuse".into() };
        if self.on_occupied == "refuse" && !valid_key(&self.guard_key) {
            return Err("Choose the field that must be empty, or allow overwriting".into());
        }
        if !self.guard_key.is_empty() && !valid_key(&self.guard_key) {
            return Err("The field to check is not a column".into());
        }
        if !self.stamp_key.is_empty() && !valid_key(&self.stamp_key) {
            return Err("The time column is not a column".into());
        }
        let mut clear = Vec::new();
        for key in self.clear_keys.drain(..) {
            if valid_key(&key) && !clear.contains(&key) && clear.len() < 40 {
                clear.push(key);
            }
        }
        self.clear_keys = clear;
        if self.set_values.keys().any(|key| key.trim() == self.match_key) {
            return Err("Also set these columns cannot include the match column".into());
        }
        self.sanitize_set_values();
        if let Some(id) = self.log_table_id.take().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            if id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                return Err("The log table is not valid".into());
            }
            self.log_table_id = Some(id);
        }
        self.mode = "update".into();
        Ok(Some(self))
    }
}

fn set_value_too_large(value: &Value) -> bool {
    serde_json::to_string(value).map(|s| s.len() > 4096).unwrap_or(true)
}

/// True when a stored cell counts as filled / occupied.
/// JSON `false` is available; JSON `true` is filled. Other types keep the
/// historical rule: null or empty/whitespace text is available.
pub fn column_is_filled(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Number(_)) => true,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => map.get("name").and_then(Value::as_str).map(|s| !s.trim().is_empty()).unwrap_or(!map.is_empty()),
    }
}

pub(crate) async fn get_binding(repo: &ClientRepository, layout_id: &str) -> Result<Option<LayoutBinding>, String> {
    let rows = q(repo, "SELECT binding_json FROM layout_data_bindings WHERE layout_id = ?1", &[DVal::t(layout_id)]).await?;
    let Some(mut binding) = rows.first().and_then(|r| r[0].text()).and_then(|s| serde_json::from_str::<LayoutBinding>(&s).ok()) else { return Ok(None) };
    // Migration of a binding saved before destinations existed: an e-sign
    // binding is E-signature, plus Data collection when this layout wrote
    // data records before (its table is taken from the newest record).
    if binding.destinations.is_none() && binding.esign.is_some() {
        let prior = q(repo, "SELECT r.table_id FROM data_records r JOIN data_tables t ON t.id = r.table_id WHERE r.layout_id = ?1 AND t.archived_at IS NULL ORDER BY r.received_at DESC LIMIT 1", &[DVal::t(layout_id)]).await?;
        if let Some(table_id) = prior.first().map(|r| r[0].s()) {
            binding.table_id = Some(table_id);
            binding.destinations = Some(vec!["data".into(), "esign".into()]);
            binding.multi = true;
        }
    }
    Ok(Some(binding))
}

pub(crate) async fn set_binding(repo: &ClientRepository, layout_id: &str, binding: &LayoutBinding) -> Result<(), String> {
    let json = serde_json::to_string(binding).map_err(|e| e.to_string())?;
    tx(repo, &[
        st("DELETE FROM layout_data_bindings WHERE layout_id = ?1", vec![DVal::t(layout_id)]),
        st("INSERT INTO layout_data_bindings (layout_id, binding_json, updated_at) VALUES (?1, ?2, ?3)", vec![DVal::t(layout_id), DVal::t(json), DVal::t(now())]),
    ])
    .await
    .map_err(|e| match e { TxError::Other(m) => m, TxError::Expectation(_) => "binding conflict".into() })?;
    Ok(())
}

pub(crate) fn widget_field_id(widget: &crate::models::Widget) -> Option<String> {
    widget.props.get("data_field_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

/// The field of destination `dest` ("data" or "esign") a widget saves to:
/// `props.dest_fields[dest]`, else the older single `data_field_id` when it is
/// of that destination's kind (e-sign ids look like `f.key`, `r.col`, `$code`).
pub(crate) fn widget_dest_field(widget: &crate::models::Widget, dest: &str) -> Option<String> {
    if let Some(v) = widget.props.get("dest_fields").and_then(|d| d.get(dest)).and_then(Value::as_str).filter(|s| !s.is_empty()) {
        return Some(v.to_string());
    }
    let legacy = widget_field_id(widget)?;
    let esign_like = legacy.starts_with("f.") || legacy.starts_with("r.") || legacy.starts_with('$');
    match dest {
        "esign" if esign_like => Some(legacy),
        "data" if !esign_like => Some(legacy),
        _ => None,
    }
}

/// The key the player gives a widget's value when it has no mapped field
/// (mirror of `interactiveFallbackKey` in player.js).
pub(crate) fn fallback_key(widget: &crate::models::Widget) -> String {
    let p = &widget.props;
    let raw = p.get("dataField").and_then(Value::as_str).filter(|s| !s.is_empty())
        .or_else(|| p.get("label").and_then(Value::as_str).filter(|s| !s.is_empty()))
        .map(str::to_string)
        .unwrap_or_else(|| format!("w_{}", widget.id));
    let mut out = String::new();
    let mut last_us = true;
    for c in raw.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() { out.push(c); last_us = false; } else if !last_us { out.push('_'); last_us = true; }
    }
    let out = out.trim_matches('_').to_string();
    let mut out = if out.is_empty() { format!("w_{}", widget.id.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect::<String>()) } else { out };
    if !out.chars().next().map(|c| c.is_ascii_lowercase()).unwrap_or(false) { out = format!("w_{out}"); }
    out.chars().take(63).collect()
}

pub(crate) fn widget_type_name(widget: &crate::models::Widget) -> String {
    serde_json::to_value(&widget.widget_type).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

pub(crate) const FORM_WIDGETS: &[&str] = &["textbox", "dropdown", "radio", "checkbox", "checkbox-list", "directory-person"];

/// Interactive widgets that submit a value with the form. `required` on these
/// widgets is independent of the mapped table column's required flag.
pub(crate) const REQUIRED_INPUT_WIDGETS: &[&str] = &[
    "textbox", "dropdown", "radio", "checkbox", "checkbox-list", "directory-person", "scanner-input",
];

fn snapshot_widget_type(widget: &Value) -> String {
    let raw = widget
        .get("widget_type")
        .or_else(|| widget.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    crate::widget_registry::canonical_wire(raw).to_string()
}

fn widget_prop_required(props: &Value) -> bool {
    props.get("required").and_then(Value::as_bool) == Some(true)
}

fn checkbox_is_checked(value: &Value) -> bool {
    match value {
        Value::Bool(true) => true,
        Value::Number(n) if n.as_i64() == Some(1) => true,
        Value::String(s) => matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "true" | "yes" | "y" | "1" | "on" | "checked"
        ),
        _ => false,
    }
}

/// Empty/missing for a required interactive widget.
/// Text-like widgets: trimmed empty. Dropdown/radio/directory: no selection.
/// Checkbox-list: no items. Standalone checkbox: unchecked.
pub(crate) fn required_widget_value_missing(widget_type: &str, value: &Value) -> bool {
    match widget_type {
        "checkbox" => !checkbox_is_checked(value),
        "checkbox-list" => match value {
            Value::Array(items) => items.iter().all(is_blank),
            other => is_blank(other),
        },
        "directory-person" => {
            if let Some(map) = value.as_object() {
                map.get("name").map(is_blank).unwrap_or(true)
            } else {
                is_blank(value)
            }
        }
        _ => is_blank(value),
    }
}

fn capture_widget_key(capture: &Value, widget_id: &str) -> Option<String> {
    if let Some(key) = capture
        .get("widget_keys")
        .and_then(Value::as_object)
        .and_then(|keys| keys.get(widget_id))
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
    {
        return Some(key.to_string());
    }
    capture.get("destinations").and_then(Value::as_array).into_iter().flatten().find_map(|dest| {
        dest.get("widget_keys")
            .and_then(Value::as_object)
            .and_then(|keys| keys.get(widget_id))
            .and_then(Value::as_str)
            .filter(|key| !key.is_empty())
            .map(str::to_string)
    })
}

fn submitted_widget_value(widget: &Value, payload: &SubmitPayload, capture: &Value) -> Value {
    let id = widget.get("id").and_then(Value::as_str).unwrap_or("");
    if !id.is_empty() {
        if let Some(value) = payload.widget_values.get(id) {
            return value.clone();
        }
    }
    if let Some(key) = capture_widget_key(capture, id) {
        if let Some(value) = payload.values.get(&key) {
            return value.clone();
        }
    }
    if let Ok(parsed) = serde_json::from_value::<crate::models::Widget>(widget.clone()) {
        let key = fallback_key(&parsed);
        if let Some(value) = payload.values.get(&key) {
            return value.clone();
        }
    }
    Value::Null
}

fn widget_required_label(widget: &Value) -> String {
    widget
        .get("props")
        .and_then(|props| props.get("label"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_string)
        .or_else(|| widget.get("id").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| "Field".into())
}

/// Required interactive widgets that are blank in this submission.
pub(crate) fn required_widget_errors(snapshot: &Value, payload: &SubmitPayload) -> Vec<FieldError> {
    let capture = snapshot.get("data_capture").unwrap_or(snapshot);
    let mut errors = Vec::new();
    for widget in snapshot.get("widgets").and_then(Value::as_array).into_iter().flatten() {
        let widget_type = snapshot_widget_type(widget);
        if !REQUIRED_INPUT_WIDGETS.contains(&widget_type.as_str()) {
            continue;
        }
        let props = widget.get("props").cloned().unwrap_or(Value::Null);
        if !widget_prop_required(&props) {
            continue;
        }
        let value = submitted_widget_value(widget, payload, capture);
        if required_widget_value_missing(&widget_type, &value) {
            let id = widget.get("id").and_then(Value::as_str).unwrap_or("");
            let label = widget_required_label(widget);
            errors.push(FieldError {
                key: if id.is_empty() { label.clone() } else { format!("w:{id}") },
                label,
                message: "Required".into(),
            });
        }
    }
    errors
}

pub(crate) fn required_widget_refusal(errors: &[FieldError]) -> Response {
    let names: Vec<&str> = errors.iter().map(|error| error.label.as_str()).collect();
    let error = if names.is_empty() {
        "Required fields are missing".to_string()
    } else {
        format!("Required: {}", names.join(", "))
    };
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": error, "errors": errors})),
    )
        .into_response()
}

/// Look up a published widget and refuse a blank payload when that widget is required.
pub(crate) async fn refuse_blank_required_legacy_widget(
    repo: &ClientRepository,
    layout_id: Option<&str>,
    widget_id: &str,
    payload: &Value,
) -> Option<String> {
    let layout_id = layout_id.filter(|id| !id.is_empty())?;
    let layout = repo.get_published_layout(layout_id).await.ok().flatten()?;
    let widget = layout.widgets.iter().find(|widget| widget.id == widget_id)?;
    let widget_type = widget_type_name(widget);
    if !REQUIRED_INPUT_WIDGETS.contains(&widget_type.as_str()) {
        return None;
    }
    if !widget_prop_required(&widget.props) {
        return None;
    }
    if !required_widget_value_missing(&widget_type, payload) {
        return None;
    }
    let label = widget
        .props
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or(widget_id);
    Some(format!("Required: {label}"))
}

/// Rebuild the used-by index for one layout. Called after every layout save.
pub(crate) async fn sync_layout_bindings(repo: &ClientRepository, layout: &crate::models::Layout) -> Result<(), String> {
    let binding = get_binding(repo, &layout.id).await?;
    let mut statements = vec![st("DELETE FROM layout_field_bindings WHERE layout_id = ?1", vec![DVal::t(&layout.id)])];
    if let Some(table_id) = binding.filter(|b| b.has("data")).and_then(|b| b.table_id) {
        for widget in &layout.widgets {
            if let Some(field_id) = widget_dest_field(widget, "data") {
                statements.push(st(
                    "INSERT INTO layout_field_bindings (layout_id, widget_id, table_id, field_id) VALUES (?1, ?2, ?3, ?4)",
                    vec![DVal::t(&layout.id), DVal::t(&widget.id), DVal::t(&table_id), DVal::t(field_id)],
                ));
            }
        }
    }
    tx(repo, &statements).await.map_err(|e| match e { TxError::Other(m) => m, TxError::Expectation(_) => "binding index conflict".into() })?;
    Ok(())
}

/// Problems that block publishing, plus warnings shown in the editor.
pub(crate) async fn binding_report(repo: &ClientRepository, layout: &crate::models::Layout) -> Result<(Vec<String>, Vec<String>, Option<(TableRow, Vec<FieldSpec>, LayoutBinding)>), String> {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let form_widgets: Vec<&crate::models::Widget> = layout.widgets.iter().filter(|w| FORM_WIDGETS.contains(&widget_type_name(w).as_str())).collect();
    if !form_widgets.is_empty() && !layout.interactive {
        warnings.push("This layout has form widgets but is not marked interactive; they will be inert on players.".into());
    }
    let Some(binding) = get_binding(repo, &layout.id).await? else { return Ok((errors, warnings, None)) };
    if !binding.has("data") { return Ok((errors, warnings, None)); }
    let Some(table_id) = binding.table_id.clone() else { return Ok((errors, warnings, None)) };
    let Some(table) = load_table(repo, &table_id).await? else {
        errors.push("The bound data table no longer exists.".into());
        return Ok((errors, warnings, None));
    };
    if table.archived_at.is_some() {
        errors.push(format!("The bound table '{}' is archived.", table.name));
    }
    let fields = load_fields(repo, &table_id).await?;
    let mut seen: Vec<String> = Vec::new();
    for widget in &form_widgets {
        let label = widget.props.get("label").and_then(Value::as_str).unwrap_or(&widget.id).to_string();
        match widget_dest_field(widget, "data") {
            None => warnings.push(format!("'{label}' is not bound to a field; its value will arrive under New data.")),
            Some(fid) => match fields.iter().find(|f| f.id == fid) {
                None => errors.push(format!("'{label}' is bound to a field that no longer exists.")),
                Some(f) if !f.visible() => errors.push(format!("'{label}' is bound to the hidden field '{}'. Restore it or bind another field.", f.label)),
                Some(_) => {
                    if seen.contains(&fid) {
                        warnings.push(format!("'{label}' shares its field with another widget."));
                    }
                    seen.push(fid);
                }
            },
        }
    }
    for f in fields.iter().filter(|f| f.visible() && f.required && f.default.is_none()) {
        if !seen.contains(&f.id) {
            errors.push(format!("Required field '{}' has no widget on this layout, so no submission could pass.", f.label));
        }
    }
    if !layout.widgets.iter().any(|w| widget_type_name(w) == "button" && w.props.get("action").and_then(Value::as_str) == Some("submit_page"))
        && !layout.widgets.iter().any(|w| widget_type_name(w) == "countdown" && w.props.get("expiry_action").and_then(Value::as_str) == Some("submit_page"))
    {
        warnings.push("No Submit button on this layout.".into());
    }
    Ok((errors, warnings, Some((table, fields, binding))))
}

fn has_submit_button(layout: &crate::models::Layout) -> bool {
    layout.widgets.iter().any(|w| widget_type_name(w) == "button" && w.props.get("action").and_then(Value::as_str) == Some("submit_page"))
        || layout.widgets.iter().any(|w| widget_type_name(w) == "countdown" && w.props.get("expiry_action").and_then(Value::as_str) == Some("submit_page"))
}

/// The same report from a separate e-sign server, through the bridge.
async fn esign_bridge_report(repo: &ClientRepository, layout: &crate::models::Layout, eb: &crate::esign_bridge::EsignBinding) -> (Vec<String>, Vec<String>, Option<crate::esign_bridge::BridgeForm>) {
    let widgets: Vec<(String, Option<String>)> = layout
        .widgets
        .iter()
        .filter(|w| FORM_WIDGETS.contains(&widget_type_name(w).as_str()))
        .map(|w| (w.props.get("label").and_then(Value::as_str).unwrap_or(&w.id).to_string(), widget_dest_field(w, "esign")))
        .collect();
    crate::esign_bridge::check_binding(repo, eb, &widgets, has_submit_button(layout)).await
}

/// Everything the editor and the publish step need to know about the
/// destinations of one layout: a report per destination and the pieces that
/// get pinned into the published capture.
#[derive(Default)]
pub(crate) struct DestParts {
    pub dests: Vec<String>,
    pub data_errors: Vec<String>,
    pub data_warnings: Vec<String>,
    pub data: Option<(TableRow, Vec<FieldSpec>)>,
    pub esign_errors: Vec<String>,
    pub esign_warnings: Vec<String>,
    /// The e-sign destination is served by the bridge (a separate e-sign server).
    pub esign_bridge: Option<crate::esign_bridge::BridgeForm>,
    pub google_errors: Vec<String>,
    pub google_warnings: Vec<String>,
    pub google: Option<crate::destinations::GoogleBinding>,
}

pub(crate) async fn destination_parts(repo: &ClientRepository, layout: &crate::models::Layout, binding: &LayoutBinding) -> Result<DestParts, String> {
    let mut parts = DestParts { dests: binding.effective_destinations(), ..Default::default() };
    if binding.has("data") {
        let (e, w, bound) = binding_report(repo, layout).await?;
        parts.data_errors = e;
        parts.data_warnings = w;
        parts.data = bound.map(|(t, f, _)| (t, f));
        if binding.table_id.is_none() && parts.dests.len() > 1 {
            parts.data_warnings.push("Data collection: no table is chosen, so nothing is saved there.".into());
        }
    }
    if binding.has("esign") {
        if let Some(eb) = &binding.esign {
            if crate::esign_bridge::mode_active() {
                let (e, w, bound) = esign_bridge_report(repo, layout, eb).await;
                parts.esign_errors = e;
                parts.esign_warnings = w;
                parts.esign_bridge = bound;
            } else {
                parts.esign_errors.push(ESIGN_OFF.into());
            }
        }
    }
    if binding.has("google") {
        match &binding.google {
            Some(g) if !g.spreadsheet.is_empty() => {
                if g.columns.is_empty() { parts.google_errors.push("Google: choose at least one form widget to send as a column.".into()); }
                for c in &g.columns {
                    if !layout.widgets.iter().any(|w| w.id == c.widget_id) {
                        parts.google_errors.push(format!("Google: the column '{}' belongs to a widget that is no longer on this layout.", c.header));
                    }
                }
                if !crate::destinations::google_status(repo).await.configured {
                    parts.google_warnings.push("Google is not connected yet. Submissions are kept and sent as soon as it is.".into());
                }
                parts.google = Some(g.clone());
            }
            _ => parts.google_errors.push("Google: choose the spreadsheet to add rows to.".into()),
        }
    }
    Ok(parts)
}

fn data_widget_keys(layout: &crate::models::Layout, fields: &[FieldSpec]) -> Value {
    let mut map = Map::new();
    for w in layout.widgets.iter().filter(|w| FORM_WIDGETS.contains(&widget_type_name(w).as_str())) {
        let key = widget_dest_field(w, "data")
            .and_then(|fid| fields.iter().find(|f| f.id == fid && f.visible()).map(|f| f.key.clone()))
            .unwrap_or_else(|| fallback_key(w));
        map.insert(w.id.clone(), json!(key));
    }
    Value::Object(map)
}

fn esign_widget_keys(layout: &crate::models::Layout, fields: &[Value]) -> Value {
    let mut map = Map::new();
    for w in layout.widgets.iter().filter(|w| FORM_WIDGETS.contains(&widget_type_name(w).as_str())) {
        if let Some(fid) = widget_dest_field(w, "esign") {
            if fields.iter().any(|f| f["key"].as_str() == Some(fid.as_str())) { map.insert(w.id.clone(), json!(fid)); }
        }
    }
    Value::Object(map)
}

/// Embed the pinned destinations into a layout about to be published.
pub(crate) async fn attach_data_capture(repo: &ClientRepository, layout: &mut crate::models::Layout) -> Result<Vec<String>, OpError> {
    layout.data_capture = None;
    let Some(binding) = get_binding(repo, &layout.id).await? else {
        let (errors, warnings, _) = binding_report(repo, layout).await?;
        if !errors.is_empty() { return Err(OpError::Conflict(errors.join(" "))); }
        return Ok(warnings);
    };
    let parts = destination_parts(repo, layout, &binding).await?;
    let mut errors: Vec<String> = Vec::new();
    errors.extend(parts.data_errors.clone());
    errors.extend(parts.esign_errors.clone());
    errors.extend(parts.google_errors.clone());
    if let Some(update) = binding.row_update.as_ref().filter(|update| update.mode == "update") {
        match &parts.data {
            Some((table, _)) if table.archived_at.is_none() => {}
            Some(_) => errors.push("Restore the table before updating a matching row.".into()),
            None => errors.push("Choose the table to update.".into()),
        }
        if let Some(log_id) = update.log_table_id.as_deref() {
            match load_table(repo, log_id).await? {
                Some(table) if table.archived_at.is_none() => {}
                Some(_) => errors.push("Restore the log table before using it.".into()),
                None => errors.push("The log table is not available.".into()),
            }
        }
    }
    if !errors.is_empty() {
        return Err(OpError::Conflict(errors.join(" ")));
    }
    let mut warnings: Vec<String> = Vec::new();
    for w in parts.data_warnings.iter().chain(&parts.esign_warnings).chain(&parts.google_warnings) {
        if !warnings.contains(w) { warnings.push(w.clone()); }
    }
    let only_esign = parts.dests == ["esign"];
    let thanks = binding.thank_you_message.clone().unwrap_or_else(|| {
        if only_esign && binding.esign.as_ref().map(|e| e.signature_required).unwrap_or(false) { "Saved. Sign it later at the kiosk.".into() } else { "Thank you!".into() }
    });
    let common = |mut v: Value| -> Value {
        v["thank_you_message"] = json!(thanks);
        v["thank_you_seconds"] = json!(binding.thank_you_seconds.unwrap_or(4));
        v["idle_seconds"] = json!(binding.idle_seconds.unwrap_or(0));
        v["consent_text"] = json!(binding.consent_text);
        v
    };
    // One entry per destination that can receive data, in the fixed order.
    let mut entries: Vec<Value> = Vec::new();
    if let Some((table, fields)) = &parts.data {
        let visible: Vec<Value> = fields.iter().filter(|f| f.visible())
            .map(|f| json!({"id": f.id, "key": f.key, "label": f.label, "type": f.field_type, "required": f.required, "config": f.config, "default": f.default}))
            .collect();
        entries.push(common(json!({
            "id": "data", "kind": "table", "table_id": table.id, "table_name": table.name, "schema_version": table.schema_version,
            "fields": visible, "consent_version": table.consent_version, "widget_keys": data_widget_keys(layout, fields),
        })));
    }
    if let Some(bf) = &parts.esign_bridge {
        // `bridge_capture` is e-sign's own pin of the form version; it is sent back with every entry.
        let mut entry = common(json!({
            "id": "esign", "kind": "esign", "via": "bridge", "table_id": format!("esign:{}", bf.id), "table_name": bf.name, "schema_version": bf.version,
            "template_id": bf.id, "esign": bf.binding, "fields": bf.fields, "consent_version": 1, "widget_keys": esign_widget_keys(layout, &bf.fields),
            "bridge_capture": bf.capture,
        }));
        entry["requires_live_esign"] = json!(crate::esign_bridge::needs_live_esign(&entry));
        entries.push(entry);
    }
    if let Some(g) = &parts.google {
        entries.push(common(json!({
            "id": "google", "kind": "google", "table_id": format!("google:{}", g.spreadsheet), "table_name": format!("Google Sheet {}", g.sheet),
            "schema_version": 1, "spreadsheet": g.spreadsheet, "sheet": g.sheet, "include_meta": g.include_meta, "columns": g.columns,
            "fields": [], "consent_version": 1, "widget_keys": g.widget_keys(),
        })));
    }
    if let Some(update) = binding.row_update.clone().filter(|update| update.mode == "update") {
        if let Some(entry) = entries.iter_mut().find(|e| e.get("id").and_then(Value::as_str) == Some("data")) {
            entry["row_update"] = serde_json::to_value(&update).unwrap_or(Value::Null);
        }
    }
    if entries.is_empty() { return Ok(warnings); }
    layout.interactive = true;
    if entries.iter().any(|e| e["id"] == "esign") {
        // The published copy always hides what is typed into the PIN box.
        for w in layout.widgets.iter_mut() {
            if widget_dest_field(w, "esign").as_deref() == Some("$pin") {
                if let Some(obj) = w.props.as_object_mut() { obj.insert("masked".into(), Value::Bool(true)); }
            }
        }
    }
    let mut capture = entries[0].clone();
    let needs_list = entries.len() > 1 || entries[0]["id"] == "google";
    if needs_list {
        capture["destinations"] = Value::Array(entries.clone());
    } else {
        // A single table or form keeps the shape older players and tools know.
        if capture["id"] == "data" { capture.as_object_mut().map(|o| { o.remove("kind"); }); }
        capture.as_object_mut().map(|o| { o.remove("id"); });
    }
    layout.data_capture = Some(capture);
    Ok(warnings)
}

pub(crate) async fn stamp_revision(repo: &ClientRepository, layout: &crate::models::Layout, revision: i64, note: Option<&str>, restored_from: Option<i64>) -> Result<(), String> {
    let (table_id, version) = layout
        .data_capture
        .as_ref()
        .map(|c| (c.get("table_id").and_then(Value::as_str).map(str::to_string), c.get("schema_version").and_then(Value::as_i64)))
        .unwrap_or((None, None));
    x(
        repo,
        "UPDATE layout_revisions SET note = ?1, restored_from = ?2, data_table_id = ?3, data_schema_version = ?4 WHERE layout_id = ?5 AND revision = ?6",
        &[DVal::ot(note), DVal::oi(restored_from), DVal::ot(table_id.as_deref()), DVal::oi(version), DVal::t(&layout.id), DVal::i(revision)],
    )
    .await
    .map(|_| ())
}

pub(crate) async fn revision_snapshot(repo: &ClientRepository, layout_id: &str, revision: Option<i64>) -> Result<Option<(i64, Value)>, String> {
    let rows = match revision {
        Some(r) => q(repo, "SELECT revision, snapshot FROM layout_revisions WHERE layout_id = ?1 AND revision = ?2", &[DVal::t(layout_id), DVal::i(r)]).await?,
        None => q(repo, "SELECT revision, snapshot FROM layout_revisions WHERE layout_id = ?1 ORDER BY revision DESC LIMIT 1", &[DVal::t(layout_id)]).await?,
    };
    Ok(rows.first().and_then(|r| Some((r[0].int()?, serde_json::from_str(&r[1].text()?).ok()?))))
}

pub(crate) async fn revision_meta(repo: &ClientRepository, layout_id: &str) -> Result<Vec<Value>, String> {
    let rows = q(repo, "SELECT revision, created_at, published_by, note, restored_from, data_table_id, data_schema_version FROM layout_revisions WHERE layout_id = ?1 ORDER BY revision DESC LIMIT 500", &[DVal::t(layout_id)]).await?;
    Ok(rows
        .iter()
        .map(|r| json!({"revision": r[0].int(), "created_at": r[1].text(), "published_by": r[2].text(), "note": r[3].text(), "restored_from": r[4].int(), "data_table_id": r[5].text(), "data_schema_version": r[6].int()}))
        .collect())
}

/// Widget-level diff between two layout snapshots.
pub fn diff_layouts(old: &Value, new: &Value) -> Value {
    let widgets = |v: &Value| -> Vec<Value> { v.get("widgets").and_then(Value::as_array).cloned().unwrap_or_default() };
    let (a, b) = (widgets(old), widgets(new));
    let id = |w: &Value| w.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let label = |w: &Value| {
        let t = w.get("widget_type").or_else(|| w.get("type")).and_then(Value::as_str).unwrap_or("widget").to_string();
        w.get("props").and_then(|p| p.get("label").or_else(|| p.get("content"))).and_then(Value::as_str).map(|l| format!("{t} '{l}'")).unwrap_or(t)
    };
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    for w in &b {
        match a.iter().find(|o| id(o) == id(w)) {
            None => added.push(json!({"id": id(w), "label": label(w)})),
            Some(o) => {
                let mut what = Vec::new();
                for k in ["x", "y", "w", "h"] {
                    let (p, n) = (o.get(k).and_then(Value::as_f64).unwrap_or(0.0), w.get(k).and_then(Value::as_f64).unwrap_or(0.0));
                    if (p - n).abs() > 0.05 && !what.contains(&"position") {
                        what.push("position");
                    }
                }
                if o.get("z") != w.get("z") { what.push("layer"); }
                let (po, pn) = (o.get("props").cloned().unwrap_or(Value::Null), w.get("props").cloned().unwrap_or(Value::Null));
                if po.get("data_field_id") != pn.get("data_field_id") { what.push("field binding"); }
                let strip = |p: &Value| { let mut p = p.clone(); if let Some(m) = p.as_object_mut() { m.remove("data_field_id"); } p };
                if strip(&po) != strip(&pn) { what.push("properties"); }
                if !what.is_empty() {
                    changed.push(json!({"id": id(w), "label": label(w), "changes": what}));
                }
            }
        }
    }
    for o in &a {
        if !b.iter().any(|w| id(w) == id(o)) {
            removed.push(json!({"id": id(o), "label": label(o)}));
        }
    }
    let pin = |v: &Value| v.get("data_capture").map(|c| json!({"table_id": c.get("table_id"), "schema_version": c.get("schema_version")})).unwrap_or(Value::Null);
    let mut settings = Vec::new();
    for k in ["name", "interactive", "canvas_orientation", "page_type"] {
        if old.get(k) != new.get(k) {
            settings.push(k);
        }
    }
    json!({"added": added, "removed": removed, "changed": changed, "settings": settings, "data_pin": {"from": pin(old), "to": pin(new)}})
}

// ── Legacy migration (interactive_submissions → Legacy tables) ──────────────

async fn meta_get(repo: &ClientRepository, key: &str) -> Result<Option<String>, String> {
    Ok(q(repo, "SELECT meta_value FROM data_meta WHERE meta_key = ?1", &[DVal::t(key)]).await?.first().and_then(|r| r[0].text()))
}

fn meta_set_stmts(key: &str, value: &str) -> Vec<DStmt> {
    vec![
        st("DELETE FROM data_meta WHERE meta_key = ?1", vec![DVal::t(key)]),
        st("INSERT INTO data_meta (meta_key, meta_value) VALUES (?1, ?2)", vec![DVal::t(key), DVal::t(value)]),
    ]
}

#[derive(Clone, Debug)]
pub struct LegacyRow {
    pub id: i64,
    pub client_id: String,
    pub client_address: Option<String>,
    pub layout_id: Option<String>,
    pub layout_name: Option<String>,
    pub widget_id: String,
    pub widget_type: String,
    pub widget_label: Option<String>,
    pub field_key: Option<String>,
    pub link_id: Option<String>,
    pub payload: Value,
    pub collected_at: String,
    pub received_at: String,
}

/// One logical submission = rows with equal (client, layout, link_id) when the
/// player sent a link id, else equal (client, layout, collected_at): the old
/// player stamped every widget of one form with the same time.
pub fn group_legacy(rows: &[LegacyRow]) -> Vec<Vec<LegacyRow>> {
    fn group_key(r: &LegacyRow) -> (&String, &Option<String>, &str) {
        (&r.client_id, &r.layout_id, r.link_id.as_deref().unwrap_or(&r.collected_at))
    }
    let mut groups: Vec<Vec<LegacyRow>> = Vec::new();
    for row in rows {
        let key = group_key(row);
        match groups.iter_mut().find(|g| group_key(&g[0]) == key) {
            Some(g) => g.push(row.clone()),
            None => groups.push(vec![row.clone()]),
        }
    }
    groups
}

pub fn legacy_field_key(row: &LegacyRow) -> String {
    match row.field_key.as_deref().map(sanitize_key) {
        Some(k) if valid_key(&k) => k,
        _ => {
            let k = sanitize_key(&format!("w_{}", row.widget_id));
            if valid_key(&k) { k } else { "w_unknown".into() }
        }
    }
}

fn legacy_field_type(widget_type: &str) -> &'static str {
    match widget_type {
        "checkbox" => "bool",
        "checkbox-list" => "multiselect",
        "dropdown" | "radio" | "textbox" => "text",
        "directory-person" => "directory_person",
        _ => "long_text",
    }
}

fn legacy_value(row: &LegacyRow) -> Value {
    match (&row.payload, row.widget_type.as_str()) {
        (Value::Object(_), _) => json!(row.payload.to_string()),
        (v, _) => v.clone(),
    }
}

/// Store the field name / link id the player sent on a legacy row.
pub(crate) async fn set_legacy_field_meta(repo: &ClientRepository, id: i64, field_key: Option<&str>, link_id: Option<&str>) -> Result<(), OpError> {
    x(
        repo,
        "UPDATE interactive_submissions SET field_key = ?1, link_id = ?2 WHERE id = ?3",
        &[DVal::Text(field_key.map(str::to_string)), DVal::Text(link_id.map(str::to_string)), DVal::i(id)],
    )
    .await?;
    Ok(())
}

/// Copy new rows from `interactive_submissions` into per-layout Legacy tables.
/// Idempotent (record ids derive from the first legacy id; a watermark skips
/// rows already copied). The old table is never modified.
pub(crate) async fn sync_legacy(repo: &ClientRepository) -> Result<Value, OpError> {
    let mut copied_rows = 0usize;
    let mut created_records = 0usize;
    loop {
        let watermark: i64 = meta_get(repo, "legacy_watermark").await?.and_then(|v| v.parse().ok()).unwrap_or(0);
        let settle = (Utc::now() - chrono::Duration::seconds(LEGACY_SETTLE_SECONDS)).to_rfc3339();
        let rows = q(
            repo,
            "SELECT id, client_id, client_address, interactive_layout_id, interactive_layout_name, widget_id, widget_type, widget_label, field_key, payload_json, collected_at, received_at, link_id FROM interactive_submissions WHERE id > ?1 AND received_at < ?2 ORDER BY id LIMIT ?3",
            &[DVal::i(watermark), DVal::t(&settle), DVal::i(LEGACY_BATCH)],
        )
        .await?;
        if rows.is_empty() {
            break;
        }
        let full = rows.len() as i64 == LEGACY_BATCH;
        let mut legacy: Vec<LegacyRow> = rows
            .iter()
            .map(|r| LegacyRow {
                id: r[0].int().unwrap_or(0),
                client_id: r[1].s(),
                client_address: r[2].text(),
                layout_id: r[3].text().filter(|s| !s.is_empty()),
                layout_name: r[4].text(),
                widget_id: r[5].s(),
                widget_type: r[6].s(),
                widget_label: r[7].text(),
                field_key: r[8].text(),
                payload: r[9].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null),
                collected_at: r[10].s(),
                received_at: r[11].s(),
                link_id: r[12].text().filter(|s| !s.is_empty()),
            })
            .collect();
        if full {
            // Keep the last form together with its rows in the next batch.
            let last = legacy.last().map(|r| r.collected_at.clone()).unwrap_or_default();
            let trimmed: Vec<LegacyRow> = legacy.iter().filter(|r| r.collected_at != last).cloned().collect();
            if !trimmed.is_empty() {
                legacy = trimmed;
            }
        }
        let max_id = legacy.iter().map(|r| r.id).max().unwrap_or(watermark);
        let groups = group_legacy(&legacy);
        let mut layouts: Vec<Option<String>> = Vec::new();
        for g in &groups {
            if !layouts.contains(&g[0].layout_id) {
                layouts.push(g[0].layout_id.clone());
            }
        }
        let mut statements: Vec<DStmt> = Vec::new();
        for layout_id in layouts {
            let layout_groups: Vec<&Vec<LegacyRow>> = groups.iter().filter(|g| g[0].layout_id == layout_id).collect();
            let slug = format!("legacy-{}", sanitize_key(layout_id.as_deref().unwrap_or("unassigned")).replace('_', "-"));
            let existing = q(repo, "SELECT id FROM data_tables WHERE slug = ?1", &[DVal::t(&slug)]).await?;
            let table_id = match existing.first() {
                Some(r) => r[0].s(),
                None => {
                    let name = layout_groups.iter().rev().flat_map(|g| g.iter()).find_map(|r| r.layout_name.clone()).unwrap_or_else(|| layout_id.clone().unwrap_or_else(|| "unassigned".into()));
                    let (table, _) = create_table(
                        repo,
                        NewTable { name: &format!("Legacy: {}", name.chars().take(100).collect::<String>()), description: Some("Imported from the old interactive submissions."), fields: vec![], source: "legacy", template_id: None, pii_level: Some("unknown"), slug: Some(slug.clone()), id: None, kind: "submissions", key_field: None },
                        Some("system"),
                    )
                    .await?;
                    table.id
                }
            };
            // Add any new widget keys as fields (one schema version per sync).
            let table = load_table(repo, &table_id).await?.ok_or_else(|| OpError::Internal("legacy table missing".into()))?;
            let old_fields = load_fields(repo, &table_id).await?;
            let mut fields = old_fields.clone();
            for row in layout_groups.iter().flat_map(|g| g.iter()) {
                let key = legacy_field_key(row);
                if !fields.iter().any(|f| f.key == key) {
                    let label = row.widget_label.clone().filter(|l| !l.trim().is_empty()).unwrap_or_else(|| key.clone());
                    fields.push(FieldSpec {
                        id: Uuid::new_v4().to_string(),
                        key,
                        label: label.chars().take(MAX_LABEL_LEN).collect(),
                        field_type: legacy_field_type(&row.widget_type).into(),
                        required: false,
                        unique: false,
                        default: None,
                        config: json!({}),
                        pii: false,
                        position: fields.len() as i64,
                        added_in_version: table.schema_version + 1,
                        hidden_in_version: None,
                    });
                }
            }
            let version = if fields.len() != old_fields.len() {
                commit_schema(repo, &table, &old_fields, fields.clone(), "legacy.fields", Some("system"), vec![]).await?
            } else {
                table.schema_version
            };
            for g in layout_groups {
                let mut values = Map::new();
                for row in g.iter() {
                    values.insert(legacy_field_key(row), legacy_value(row));
                }
                let first = &g[0];
                let ids: Vec<String> = g.iter().map(|r| r.id.to_string()).collect();
                statements.push(st(
                    &format!("INSERT INTO data_records ({RECORD_COLUMNS}) VALUES (?1, ?2, ?3, ?4, NULL, ?5, NULL, ?6, ?7, NULL, NULL, ?8, ?9, 'legacy', 0, ?10, NULL) ON CONFLICT (id) DO NOTHING"),
                    vec![
                        DVal::t(format!("legacy-{}", g.iter().map(|r| r.id).min().unwrap_or(0))),
                        DVal::t(&table_id),
                        DVal::i(version),
                        DVal::ot(first.layout_id.as_deref()),
                        DVal::t(Value::Object(values).to_string()),
                        DVal::t(&first.client_id),
                        DVal::ot(first.client_address.as_deref()),
                        DVal::t(&first.collected_at),
                        DVal::t(&first.received_at),
                        DVal::t(ids.join(",")),
                    ],
                ));
                created_records += 1;
            }
        }
        copied_rows += legacy.len();
        statements.extend(meta_set_stmts("legacy_watermark", &max_id.to_string()));
        statements.extend(meta_set_stmts("legacy_synced_at", &now()));
        tx(repo, &statements).await.map_err(|e| tx_err(e, "Legacy import"))?;
        if !full {
            break;
        }
    }
    Ok(json!({"rows": copied_rows, "records": created_records}))
}

// ── Submit (player) ─────────────────────────────────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubmitPayload {
    pub id: String,
    pub client_id: String,
    #[serde(default)]
    pub display_index: Option<i64>,
    pub layout_id: String,
    #[serde(default)]
    pub layout_revision: Option<i64>,
    #[serde(default)]
    pub values: Map<String, Value>,
    /// Layouts with several destinations (or tested in a preview) also send
    /// each widget's value by widget id, so every destination can map it.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub widget_values: Map<String, Value>,
    #[serde(default)]
    pub collected_at: Option<String>,
    #[serde(default)]
    pub consent: Option<bool>,
    #[serde(default)]
    pub session_id: Option<String>,
    /// Open sign-in row to close when this submission is saved.
    #[serde(default)]
    pub close_record_id: Option<String>,
}

pub(crate) enum SubmitOutcome {
    Saved(Value),
    Duplicate(Value),
}

pub(crate) async fn submit_record(repo: &ClientRepository, p: SubmitPayload, verified: bool, client_address: Option<&str>) -> Result<SubmitOutcome, Response> {
    let bad = |code: StatusCode, msg: &str| (code, Json(json!({"error": msg}))).into_response();
    if !valid_record_id(&p.id) {
        return Err(bad(StatusCode::BAD_REQUEST, "id must be a UUID"));
    }
    if p.layout_id.is_empty() || p.layout_id.len() > 128 || p.layout_id.chars().any(char::is_control) {
        return Err(bad(StatusCode::BAD_REQUEST, "invalid layout_id"));
    }
    let Some((revision, snapshot)) = revision_snapshot(repo, &p.layout_id, p.layout_revision).await.map_err(|e| OpError::Internal(e).into_response())? else {
        return Err(bad(if REQUIRE_PUBLISHED_REVISION { StatusCode::CONFLICT } else { StatusCode::NOT_FOUND }, "This layout revision is not published"));
    };
    let Some(capture) = snapshot.get("data_capture").filter(|c| c.is_object()) else {
        return Err(bad(StatusCode::CONFLICT, "This layout revision does not collect data"));
    };
    // Refuse revisions published for the removed built-in e-sign add-on before any destination
    // validates or stores anything, so a multi-destination form writes nothing anywhere.
    if uses_builtin_esign(capture) {
        return Err(bad(StatusCode::CONFLICT, BUILTIN_ESIGN_REMOVED));
    }
    let required_errors = required_widget_errors(&snapshot, &p);
    if !required_errors.is_empty() {
        return Err(required_widget_refusal(&required_errors));
    }
    let close_for_checkin = p.close_record_id.clone();
    let values_for_checkin = p.values.clone();
    let widgets_for_checkin = p.widget_values.clone();
    let outcome = if capture.get("destinations").map(Value::is_array).unwrap_or(false) {
        crate::destinations::submit(repo, p, verified, client_address, revision, capture).await
    } else {
        submit_to_capture(repo, p, verified, client_address, revision, capture).await
    };
    if let Ok(SubmitOutcome::Saved(_)) = &outcome {
        if let Some(id) = close_for_checkin.as_deref().filter(|id| valid_record_id(id)) {
            if let Err(error) = directory::close_checkin_entry(repo, &snapshot, id, &values_for_checkin, &widgets_for_checkin).await {
                log::warn!("could not close checkout {id}: {error}");
            }
        }
    }
    outcome
}

/// True when the capture (or one of its destinations) targets the built-in e-sign add-on that
/// 0.1.20 removed: kind `esign` without `via: "bridge"`.
pub(crate) fn uses_builtin_esign(capture: &Value) -> bool {
    let builtin = |c: &Value| c.get("kind").and_then(Value::as_str) == Some("esign") && c.get("via").and_then(Value::as_str) != Some("bridge");
    match capture.get("destinations").and_then(Value::as_array) {
        Some(list) => list.iter().any(builtin),
        None => builtin(capture),
    }
}

/// Deliver one submission to a single published destination (a table or an e-sign form).
pub(crate) async fn submit_to_capture(repo: &ClientRepository, p: SubmitPayload, verified: bool, client_address: Option<&str>, revision: i64, capture: &Value) -> Result<SubmitOutcome, Response> {
    let bad = |code: StatusCode, msg: &str| (code, Json(json!({"error": msg}))).into_response();
    if capture.get("kind").and_then(Value::as_str) == Some("esign") {
        let _ = verified;
        if capture.get("via").and_then(Value::as_str) == Some("bridge") {
            return crate::destinations::bridge_submit(repo, p, revision, capture, client_address).await;
        }
        // A revision published for the built-in e-sign add-on (removed in 0.1.20). Nothing is stored.
        return Err(bad(StatusCode::CONFLICT, BUILTIN_ESIGN_REMOVED));
    }
    let table_id = capture.get("table_id").and_then(Value::as_str).unwrap_or("").to_string();
    let version = capture.get("schema_version").and_then(Value::as_i64).unwrap_or(0);
    let table = load_table(repo, &table_id).await.map_err(|e| OpError::Internal(e).into_response())?;
    let Some(table) = table.filter(|t| t.archived_at.is_none()) else {
        return Err(bad(StatusCode::CONFLICT, "The data table for this layout is not available"));
    };
    let fields = version_fields(repo, &table_id, version).await.map_err(|e| OpError::Internal(e).into_response())?.unwrap_or_default();
    // Duplicate (idempotent replay)?
    let existing = q(repo, "SELECT table_id FROM data_records WHERE id = ?1", &[DVal::t(&p.id)]).await.map_err(|e| OpError::Internal(e).into_response())?;
    if let Some(row) = existing.first() {
        if row[0].s() != table_id {
            return Err(bad(StatusCode::CONFLICT, "id already used"));
        }
        return Ok(SubmitOutcome::Duplicate(json!({"status": "duplicate", "id": p.id, "table_id": table_id})));
    }
    if capture.get("row_update").and_then(|v| v.get("mode")).and_then(Value::as_str) == Some("update") {
        return directory::apply_kiosk_update(repo, &p, verified, client_address, revision, capture, &table, &fields).await;
    }
    let (values, extras) = match check_submitted(repo, &fields, &p.values).await {
        Ok(v) => v,
        Err(errors) => return Err((StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": "Please check the highlighted fields", "errors": errors}))).into_response()),
    };
    let collected_at = p
        .collected_at
        .as_deref()
        .filter(|s| s.len() <= 64)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc).to_rfc3339())
        .unwrap_or_else(now);
    let consent_version = if p.consent == Some(true) { Some(table.consent_version) } else { None };
    let session = p.session_id.as_deref().filter(|s| s.len() <= 64 && !s.chars().any(char::is_control));
    let mut statements = vec![st_expect(
        &format!("INSERT INTO data_records ({RECORD_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'player', ?14, NULL, NULL) ON CONFLICT (id) DO NOTHING"),
        vec![
            DVal::t(&p.id), DVal::t(&table_id), DVal::i(version), DVal::t(&p.layout_id), DVal::i(revision),
            DVal::t(Value::Object(values.clone()).to_string()),
            DVal::ot(if extras.is_empty() { None } else { Some(Value::Object(extras.clone()).to_string()) }.as_deref()),
            DVal::t(&p.client_id), DVal::ot(if STORE_CLIENT_ADDRESS { client_address } else { None }), DVal::ot(session),
            DVal::oi(consent_version), DVal::t(&collected_at), DVal::t(now()), DVal::i(verified as i64),
        ],
    )];
    let mut unique_fields: Vec<&FieldSpec> = Vec::new();
    for f in fields.iter().filter(|f| f.unique && f.visible()) {
        if let Some(v) = values.get(&f.key) {
            unique_fields.push(f);
            statements.push(st_expect(
                "INSERT INTO data_unique_keys (table_id, field_id, value_hash, record_id) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (table_id, field_id, value_hash) DO NOTHING",
                vec![DVal::t(&table_id), DVal::t(&f.id), DVal::t(unique_hash(v)), DVal::t(&p.id)],
            ));
        }
    }
    match tx(repo, &statements).await {
        Ok(_) => {
            // Validation and unique keys stay on the published snapshot so older
            // layouts keep working. Reporting flags are live column settings, so
            // enabling or disabling reporting takes effect without republishing.
            let report_fields = match load_fields(repo, &table_id).await {
                Ok(live) => live,
                Err(error) => {
                    log::warn!("data reporting live fields failed for table {table_id}: {error}");
                    Vec::new()
                }
            };
            reporting::capture_insert_best_effort(
                repo, &table, &report_fields, &p.id, Some(&p.id), "kiosk_insert", &values,
            ).await;
            if let Some(close_id) = p.close_record_id.as_deref().filter(|id| valid_record_id(id)) {
                if let Err(error) = crate::google_directory::close_open_entry(repo, &fields, &table_id, close_id, &values).await {
                    log::warn!("could not close open entry {close_id}: {error}");
                }
            }
            crate::show_on_trigger::notify_table_changed(repo, &table_id).await;
            Ok(SubmitOutcome::Saved(json!({"status": "saved", "id": p.id, "table_id": table_id, "schema_version": version, "layout_revision": revision})))
        }
        Err(TxError::Expectation(0)) => Ok(SubmitOutcome::Duplicate(json!({"status": "duplicate", "id": p.id, "table_id": table_id}))),
        Err(TxError::Expectation(index)) => {
            let f = unique_fields.get(index - 1);
            let errors = f.map(|f| vec![FieldError { key: f.key.clone(), label: f.label.clone(), message: "Already submitted".into() }]).unwrap_or_default();
            Err((StatusCode::CONFLICT, Json(json!({"error": "This value was already submitted", "errors": errors}))).into_response())
        }
        Err(TxError::Other(m)) => Err(OpError::Internal(m).into_response()),
    }
}

// ── Queries for the admin UI ────────────────────────────────────────────────

pub(crate) async fn used_by(repo: &ClientRepository, table_id: &str) -> Result<Vec<Value>, String> {
    let rows = q(repo, "SELECT b.layout_id, b.widget_id, b.field_id, l.name FROM layout_field_bindings b LEFT JOIN layouts l ON l.id = b.layout_id WHERE b.table_id = ?1 ORDER BY l.name", &[DVal::t(table_id)]).await?;
    let bound = q(repo, "SELECT layout_id, binding_json FROM layout_data_bindings", &[]).await?;
    let mut out: Vec<Value> = rows.iter().map(|r| json!({"layout_id": r[0].s(), "widget_id": r[1].s(), "field_id": r[2].s(), "layout_name": r[3].text()})).collect();
    for r in bound {
        let b: LayoutBinding = r[1].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        if b.table_id.as_deref() == Some(table_id) && !out.iter().any(|v| v["layout_id"] == json!(r[0].s())) {
            let name = q(repo, "SELECT name FROM layouts WHERE id = ?1", &[DVal::t(r[0].s())]).await?.first().and_then(|n| n[0].text());
            out.push(json!({"layout_id": r[0].s(), "widget_id": null, "field_id": null, "layout_name": name}));
        }
    }
    Ok(out)
}

pub(crate) async fn count_records(repo: &ClientRepository) -> Result<Vec<(String, i64)>, String> {
    let rows = q(repo, "SELECT table_id, COUNT(*) FROM data_records WHERE deleted_at IS NULL GROUP BY table_id", &[]).await?;
    Ok(rows.iter().map(|r| (r[0].s(), r[1].int().unwrap_or(0))).collect())
}

#[derive(Debug, Deserialize, Default)]
pub struct RecordQuery {
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub before: Option<String>,
    #[serde(default)]
    pub layout_id: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub include_deleted: Option<bool>,
    #[serde(default)]
    pub include_hidden: Option<bool>,
    /// Field key to sort by. Absent keeps the stored order (newest first).
    #[serde(default)]
    pub sort: Option<String>,
    /// `asc` or `desc`. Blanks stay last either way.
    #[serde(default)]
    pub dir: Option<String>,
}

fn bounded_filter(value: Option<&String>) -> Result<Option<String>, OpError> {
    match value.map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) if s.len() <= 200 && !s.chars().any(char::is_control) => Ok(Some(s.to_string())),
        Some(_) => Err(OpError::Invalid("invalid filter".into())),
    }
}

/// One page of records and the cursor for the following page, if this page is full.
/// Without `sort`, the order is newest first and the cursor is `received_at|id`.
/// With `sort`, the order is that column (blanks last) and the cursor continues it.
pub(crate) async fn list_records(repo: &ClientRepository, table_id: &str, query: &RecordQuery, fields: &[FieldSpec], limit: i64) -> Result<(Vec<Value>, Option<String>), OpError> {
    let sort = record_sort(query, fields)?;
    let mut filters = String::new();
    let mut params = vec![DVal::t(table_id)];
    if !query.include_deleted.unwrap_or(false) {
        filters.push_str(" AND deleted_at IS NULL");
    }
    if sort.is_none() {
        if let Some(cursor) = bounded_filter(query.before.as_ref())? {
            if cursor.starts_with("s1|") {
                return Err(OpError::Invalid("invalid cursor".into()));
            }
            let (at, id) = cursor.split_once('|').ok_or_else(|| OpError::Invalid("invalid cursor".into()))?;
            params.push(DVal::t(at));
            params.push(DVal::t(id));
            filters.push_str(&format!(" AND (received_at < ?{} OR (received_at = ?{} AND id < ?{}))", params.len() - 1, params.len() - 1, params.len()));
        }
    }
    if let Some(layout) = bounded_filter(query.layout_id.as_ref())? {
        params.push(DVal::t(layout));
        filters.push_str(&format!(" AND layout_id = ?{}", params.len()));
    }
    if let Some(client) = bounded_filter(query.client_id.as_ref())? {
        params.push(DVal::t(client));
        filters.push_str(&format!(" AND client_id = ?{}", params.len()));
    }
    if let Some(text) = bounded_filter(query.q.as_ref())? {
        params.push(DVal::t(format!("%{}%", text.to_lowercase().replace(['%', '_'], ""))));
        filters.push_str(&format!(" AND (LOWER(values_json) LIKE ?{0} OR LOWER(COALESCE(extras_json, '')) LIKE ?{0})", params.len()));
    }
    let sql = match &sort {
        None => {
            params.push(DVal::i(limit));
            format!("SELECT {RECORD_COLUMNS} FROM data_records WHERE table_id = ?1{filters} ORDER BY received_at DESC, id DESC LIMIT ?{}", params.len())
        }
        Some(spec) => sorted_record_sql(&filters, &mut params, spec, query.before.as_deref(), limit)?,
    };
    let rows = q(repo, &sql, &params).await?;
    let mut records = Vec::with_capacity(rows.len());
    let mut tails = Vec::with_capacity(rows.len());
    for row in &rows {
        if sort.is_some() {
            tails.push((row.get(17).and_then(DVal::text).unwrap_or_default(), row.get(18).and_then(DVal::text).unwrap_or_default(), row[0].s()));
        }
        records.push(record_from_row(row));
    }
    let full = records.len() as i64 == limit;
    let next = if !full {
        None
    } else if let Some(spec) = &sort {
        let (blank, key, id) = tails.last().cloned().unwrap_or_default();
        Some(encode_sort_cursor(spec, &blank, &key, &id))
    } else {
        records.last().map(|r| format!("{}|{}", r["received_at"].as_str().unwrap_or(""), r["id"].as_str().unwrap_or("")))
    };
    Ok((records, next))
}

struct RecordSort {
    key: String,
    mode: &'static str,
    desc: bool,
}

fn record_sort(query: &RecordQuery, fields: &[FieldSpec]) -> Result<Option<RecordSort>, OpError> {
    let Some(key) = bounded_filter(query.sort.as_ref())? else { return Ok(None) };
    if !valid_key(&key) {
        return Err(OpError::Invalid("invalid sort column".into()));
    }
    let field = fields.iter().find(|f| f.key == key).ok_or_else(|| OpError::Invalid("invalid sort column".into()))?;
    let dir = query.dir.as_deref().unwrap_or("asc").trim();
    let desc = match dir {
        "" | "asc" => false,
        "desc" => true,
        _ => return Err(OpError::Invalid("sort direction must be asc or desc".into())),
    };
    Ok(Some(RecordSort { key, mode: sort_mode(&field.field_type), desc }))
}

fn sort_mode(field_type: &str) -> &'static str {
    match field_type {
        "integer" | "number" => "number",
        "date" | "datetime" => "date",
        _ => "text",
    }
}

fn encode_sort_cursor(spec: &RecordSort, blank: &str, key: &str, id: &str) -> String {
    let dir = if spec.desc { "desc" } else { "asc" };
    format!("s1|{dir}|{}|{}|{blank}|{}|{id}", spec.mode, spec.key, base64_sort_key(key))
}

fn base64_sort_key(key: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key.as_bytes())
}

fn decode_sort_key(encoded: &str) -> Result<String, OpError> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded).map_err(|_| OpError::Invalid("invalid cursor".into()))?;
    String::from_utf8(bytes).map_err(|_| OpError::Invalid("invalid cursor".into()))
}

fn sorted_record_sql(filters: &str, params: &mut Vec<DVal>, spec: &RecordSort, before: Option<&str>, limit: i64) -> Result<String, OpError> {
    params.push(DVal::t(&spec.key));
    let key_param = params.len();
    let cell = format!("btrim(COALESCE((CASE WHEN left(ltrim(values_json), 1) = '{{' THEN values_json::jsonb ELSE '{{}}'::jsonb END ->> ?{key_param}), ''))");
    let (blank_sql, key_sql) = match spec.mode {
        "number" => (
            format!("(CASE WHEN {cell} ~ '^-?[0-9]+(\\.[0-9]+)?$' THEN 0 ELSE 1 END)"),
            format!("(CASE WHEN {cell} ~ '^-?[0-9]+(\\.[0-9]+)?$' THEN ({cell})::numeric::text ELSE '' END)"),
        ),
        "date" => (
            format!("(CASE WHEN {cell} ~ '^[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}' THEN 0 ELSE 1 END)"),
            format!("(CASE WHEN {cell} ~ '^[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}' THEN {cell} ELSE '' END)"),
        ),
        _ => (
            format!("(CASE WHEN {cell} = '' THEN 1 ELSE 0 END)"),
            format!("(CASE WHEN {cell} = '' THEN '' ELSE data_natural_key({cell}) END)"),
        ),
    };
    let mut cursor_sql = String::new();
    if let Some(cursor) = before.map(str::trim).filter(|s| !s.is_empty()) {
        let (blank, sort_key, id) = decode_sort_cursor(spec, cursor)?;
        params.push(DVal::t(blank));
        let blank_p = params.len();
        params.push(DVal::t(sort_key));
        let key_p = params.len();
        params.push(DVal::t(id));
        let id_p = params.len();
        let cmp = if spec.desc { "<" } else { ">" };
        let key_cmp = if spec.mode == "number" {
            format!("NULLIF(sort_key, '')::numeric {cmp} NULLIF(?{key_p}, '')::numeric")
        } else {
            format!("sort_key {cmp} ?{key_p}")
        };
        let key_eq = if spec.mode == "number" {
            format!("NULLIF(sort_key, '')::numeric = NULLIF(?{key_p}, '')::numeric")
        } else {
            format!("sort_key = ?{key_p}")
        };
        // blank is the text '0' or '1', compared as text so the cursor parameter stays text.
        cursor_sql = format!(
            " WHERE blank > ?{blank_p} OR (blank = ?{blank_p} AND blank = '0' AND {key_cmp}) OR (blank = ?{blank_p} AND blank = '0' AND {key_eq} AND id > ?{id_p}) OR (blank = ?{blank_p} AND blank = '1' AND id > ?{id_p})"
        );
    }
    let order_key = if spec.mode == "number" {
        format!("NULLIF(sort_key, '')::numeric {}", if spec.desc { "DESC" } else { "ASC" })
    } else {
        format!("sort_key {}", if spec.desc { "DESC" } else { "ASC" })
    };
    params.push(DVal::i(limit));
    let limit_p = params.len();
    Ok(format!(
        "SELECT {RECORD_COLUMNS}, blank, sort_key FROM (SELECT {RECORD_COLUMNS}, ({blank_sql})::text AS blank, ({key_sql}) AS sort_key FROM data_records WHERE table_id = ?1{filters}) sorted{cursor_sql} ORDER BY blank::int ASC, {order_key} NULLS LAST, id ASC LIMIT ?{limit_p}"
    ))
}

fn decode_sort_cursor(spec: &RecordSort, cursor: &str) -> Result<(String, String, String), OpError> {
    let mut parts = cursor.split('|');
    let tag = parts.next().unwrap_or("");
    let dir = parts.next().unwrap_or("");
    let mode = parts.next().unwrap_or("");
    let key = parts.next().unwrap_or("");
    let blank = parts.next().unwrap_or("");
    let encoded = parts.next().unwrap_or("");
    let id = parts.next().unwrap_or("");
    if parts.next().is_some() || tag != "s1" || key != spec.key || mode != spec.mode || id.is_empty() || (blank != "0" && blank != "1") {
        return Err(OpError::Invalid("invalid cursor".into()));
    }
    let want = if spec.desc { "desc" } else { "asc" };
    if dir != want {
        return Err(OpError::Invalid("invalid cursor".into()));
    }
    Ok((blank.to_string(), decode_sort_key(encoded)?, id.to_string()))
}

pub(crate) fn mask_pii(record: &mut Value, fields: &[FieldSpec]) {
    if let Some(values) = record.get_mut("values").and_then(Value::as_object_mut) {
        for f in fields.iter().filter(|f| f.pii) {
            if let Some(v) = values.get_mut(&f.key) {
                if !v.is_null() {
                    *v = json!("•••");
                }
            }
        }
    }
    if let Some(m) = record.as_object_mut() {
        m.insert("client_address".into(), Value::Null);
    }
}

pub(crate) async fn unmatched(repo: &ClientRepository, table_id: &str) -> Result<Vec<Value>, String> {
    let rows = q(repo, "SELECT extras_json FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL AND extras_json IS NOT NULL ORDER BY received_at DESC LIMIT 5000", &[DVal::t(table_id)]).await?;
    let mut keys: Vec<(String, Vec<Value>, usize)> = Vec::new();
    for r in rows {
        let Some(extras) = r[0].text().and_then(|s| serde_json::from_str::<Map<String, Value>>(&s).ok()) else { continue };
        for (k, v) in extras {
            match keys.iter_mut().find(|e| e.0 == k) {
                Some(entry) => {
                    entry.2 += 1;
                    if entry.1.len() < 200 { entry.1.push(v); }
                }
                None => keys.push((k, vec![v], 1)),
            }
        }
    }
    Ok(keys
        .into_iter()
        .map(|(key, samples, count)| {
            let (ty, config) = infer_type(&samples);
            let shown: Vec<Value> = samples.iter().take(5).cloned().collect();
            json!({"key": key, "count": count, "samples": shown, "inferred_type": ty, "config": config, "suggested_label": key.replace('_', " ")})
        })
        .collect())
}

/// Move values for `extra_key` out of extras into `field` (backfill).
pub(crate) async fn backfill_statements(repo: &ClientRepository, table_id: &str, extra_key: &str, field: &FieldSpec) -> Result<(Vec<DStmt>, usize, usize), String> {
    let rows = q(repo, "SELECT id, values_json, extras_json FROM data_records WHERE table_id = ?1 AND extras_json IS NOT NULL", &[DVal::t(table_id)]).await?;
    let mut statements = Vec::new();
    let (mut moved, mut kept) = (0, 0);
    for r in rows {
        let Some(mut extras) = r[2].text().and_then(|s| serde_json::from_str::<Map<String, Value>>(&s).ok()) else { continue };
        let Some(raw) = extras.get(extra_key).cloned() else { continue };
        let mut values = r[1].text().and_then(|s| serde_json::from_str::<Map<String, Value>>(&s).ok()).unwrap_or_default();
        match convert_value(&raw, field) {
            Ok(v) => {
                if !v.is_null() {
                    values.insert(field.key.clone(), v);
                }
                extras.remove(extra_key);
                moved += 1;
            }
            Err(_) => {
                kept += 1;
                continue;
            }
        }
        statements.push(st(
            "UPDATE data_records SET values_json = ?1, extras_json = ?2 WHERE id = ?3",
            vec![DVal::t(Value::Object(values).to_string()), DVal::ot(if extras.is_empty() { None } else { Some(Value::Object(extras).to_string()) }.as_deref()), DVal::t(r[0].s())],
        ));
    }
    Ok((statements, moved, kept))
}

pub(crate) async fn field_values(repo: &ClientRepository, table_id: &str, key: &str) -> Result<Vec<(String, Value, Map<String, Value>)>, String> {
    let rows = q(repo, "SELECT id, values_json FROM data_records WHERE table_id = ?1", &[DVal::t(table_id)]).await?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let values = r[1].text().and_then(|s| serde_json::from_str::<Map<String, Value>>(&s).ok())?;
            let v = values.get(key).cloned()?;
            Some((r[0].s(), v, values))
        })
        .collect())
}

pub(crate) async fn export_csv(repo: &ClientRepository, table: &TableRow, fields: &[FieldSpec], include_hidden: bool, mask: bool) -> Result<String, OpError> {
    let columns: Vec<&FieldSpec> = fields.iter().filter(|f| include_hidden || f.visible()).collect();
    let mut out = String::new();
    let mut header: Vec<String> = vec!["record_id".into(), "received_at".into(), "collected_at".into()];
    header.extend(columns.iter().map(|f| csv_cell(&if f.visible() { f.label.clone() } else { format!("{} (hidden)", f.label) })));
    header.extend(["layout_id", "layout_revision", "schema_version", "client_id", "source", "new_data"].map(String::from));
    out.push_str(&header.join(","));
    out.push('\n');
    let mut cursor: Option<String> = None;
    let mut written = 0i64;
    loop {
        let (page, _) = list_records(repo, &table.id, &RecordQuery { before: cursor.clone(), ..Default::default() }, &[], MAX_PAGE).await?;
        if page.is_empty() {
            break;
        }
        for record in &page {
            let mut record = record.clone();
            if mask {
                mask_pii(&mut record, fields);
            }
            let values = record.get("values").cloned().unwrap_or_default();
            let mut cells: Vec<String> = vec![
                csv_cell(record["id"].as_str().unwrap_or("")),
                csv_cell(record["received_at"].as_str().unwrap_or("")),
                csv_cell(record["collected_at"].as_str().unwrap_or("")),
            ];
            cells.extend(columns.iter().map(|f| value_to_cell(values.get(&f.key))));
            let extras = record.get("extras").filter(|e| e.as_object().is_some_and(|m| !m.is_empty())).map(Value::to_string).unwrap_or_default();
            cells.extend([
                csv_cell(record["layout_id"].as_str().unwrap_or("")),
                record["layout_revision"].as_i64().map(|n| n.to_string()).unwrap_or_default(),
                record["schema_version"].as_i64().map(|n| n.to_string()).unwrap_or_default(),
                csv_cell(record["client_id"].as_str().unwrap_or("")),
                csv_cell(record["source"].as_str().unwrap_or("")),
                csv_cell(&extras),
            ]);
            out.push_str(&cells.join(","));
            out.push('\n');
            written += 1;
            if written >= MAX_EXPORT_ROWS {
                return Ok(out);
            }
        }
        let last = page.last().unwrap();
        cursor = Some(format!("{}|{}", last["received_at"].as_str().unwrap_or(""), last["id"].as_str().unwrap_or("")));
        if (page.len() as i64) < MAX_PAGE {
            break;
        }
    }
    Ok(out)
}

/// Build a ready form layout bound to the table.
pub fn form_layout_for(table: &TableRow, fields: &[FieldSpec], layout_id: &str, name: &str) -> Value {
    let visible: Vec<&FieldSpec> = fields.iter().filter(|f| f.visible()).collect();
    let mut widgets: Vec<Value> = Vec::new();
    widgets.push(json!({"id": Uuid::new_v4().to_string(), "widget_type": "text", "x": 5.0, "y": 3.0, "w": 90.0, "h": 9.0, "z": 1,
        "props": {"content": table.name, "font_size": 40, "color": "#ffffff", "align": "center"}}));
    // Fields and Submit stay in the top two thirds so the on-screen keyboard (bottom third) never covers them.
    let columns = if visible.len() > 4 { 2 } else { 1 };
    let col_w = if columns == 2 { 42.0 } else { 60.0 };
    let rows_per_col = visible.len().div_ceil(columns).max(1);
    let row_h = (44.0 / rows_per_col as f64 - 1.0).clamp(7.0, 14.0);
    for (index, f) in visible.iter().enumerate() {
        let col = index / rows_per_col;
        let row = index % rows_per_col;
        let x = if columns == 2 { 5.0 + col as f64 * 47.0 } else { 20.0 };
        let y = 14.0 + row as f64 * (row_h + 1.0);
        let options = f.options();
        let (widget_type, mut props) = match f.field_type.as_str() {
            "bool" => ("checkbox", json!({"label": f.label, "checked": false})),
            "select" if options.len() <= 4 => ("radio", json!({"label": f.label, "options": options, "selected": ""})),
            "select" => ("dropdown", json!({"label": f.label, "options": options})),
            "multiselect" => ("checkbox-list", json!({"label": f.label, "options": options})),
            "long_text" => ("textbox", json!({"label": f.label, "placeholder": "", "value": "", "multiline": true})),
            "directory_person" => ("directory-person", directory_widget_props(f)),
            _ => ("textbox", json!({"label": f.label, "placeholder": "", "value": "", "fill_from": f.config.get("fill_from").and_then(Value::as_str).unwrap_or("none")})),
        };
        props["data_field_id"] = json!(f.id);
        let h = if matches!(widget_type, "radio" | "checkbox-list") { (row_h * 1.0).max(10.0) } else { row_h };
        widgets.push(json!({"id": Uuid::new_v4().to_string(), "widget_type": widget_type, "x": x, "y": y, "w": col_w, "h": h, "z": 2, "props": props}));
    }
    let bottom = 14.0 + rows_per_col as f64 * (row_h + 1.0);
    widgets.push(json!({"id": Uuid::new_v4().to_string(), "widget_type": "button", "x": 38.0, "y": (bottom + 1.0).min(59.0), "w": 24.0, "h": 8.0, "z": 3,
        "props": {"label": "Submit", "action": "submit_page", "style": "primary", "targetPageId": ""}}));
    if visible.iter().any(|f| matches!(f.field_type.as_str(), "text" | "long_text" | "email" | "phone" | "integer" | "number" | "date" | "datetime" | "directory_person")) {
        widgets.push(json!({"id": Uuid::new_v4().to_string(), "widget_type": "keyboard", "x": 10.0, "y": 69.0, "w": 80.0, "h": 30.0, "z": 5,
            "props": {"label": "Keyboard", "mode": "full", "visibility": "on_focus"}}));
    }
    let at = now();
    json!({"id": layout_id, "name": name, "widgets": widgets, "interactive": true, "canvas_orientation": "landscape", "folder_id": null,
        "page_type": "single", "timing_mode": "global", "duration": 15, "shuffle": false, "items": [], "created_at": at, "updated_at": at})
}

// ── HTTP handlers ───────────────────────────────────────────────────────────

pub(crate) type Principal = Extension<crate::middleware::AuthenticatedPrincipal>;

fn can(principal: &crate::middleware::AuthenticatedPrincipal, capability: &str) -> bool {
    crate::middleware::role_has_capability(&principal.role, capability)
}

async fn table_or_404(repo: &ClientRepository, id: &str) -> Result<TableRow, OpError> {
    if id.is_empty() || id.len() > 64 || id.chars().any(char::is_control) {
        return Err(OpError::NotFound("Table not found".into()));
    }
    load_table(repo, id).await?.ok_or_else(|| OpError::NotFound("Table not found".into()))
}

pub(crate) async fn purge_expired_tables(repo: &ClientRepository) -> Result<u64, String> {
    directory::purge_expired_tables(repo).await.map_err(|error| error.to_string())
}

pub(crate) async fn list_tables_handler(State(repo): State<ClientRepository>) -> Result<Json<Value>, OpError> {
    if let Err(e) = sync_legacy(&repo).await {
        log::warn!("legacy interactive submission import failed: {e:?}");
    }
    let rows = q(&repo, &format!("SELECT {TABLE_COLUMNS} FROM data_tables ORDER BY archived_at IS NOT NULL, updated_at DESC LIMIT 1000"), &[]).await?;
    let counts = count_records(&repo).await?;
    let tables: Vec<Value> = rows
        .iter()
        .map(|r| {
            let t = table_from_row(r);
            let count = counts.iter().find(|c| c.0 == t.id).map(|c| c.1).unwrap_or(0);
            let mut v = serde_json::to_value(&t).unwrap_or_default();
            v["record_count"] = json!(count);
            v
        })
        .collect();
    Ok(Json(json!({"tables": tables, "field_types": FIELD_TYPES})))
}

pub(crate) async fn templates_handler() -> Json<Value> { Json(templates()) }

#[derive(Debug, Deserialize)]
pub(crate) struct CreateTablePayload {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    fields: Vec<FieldInput>,
    #[serde(default)]
    template: Option<String>,
    /// Legacy input accepted for compatibility; ignored when a template is chosen.
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    key_field: Option<String>,
}

pub(crate) async fn create_table_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Json(p): Json<CreateTablePayload>) -> Result<Json<Value>, OpError> {
    let (name, description, fields, source, template_id, pii, kind, key_field) = match p.template.as_deref() {
        Some(tid) => {
            let all = templates();
            let t = all.as_array().and_then(|a| a.iter().find(|t| t["id"] == json!(tid))).cloned().ok_or_else(|| OpError::Invalid("Unknown template".into()))?;
            let fields: Vec<FieldInput> = serde_json::from_value(t["fields"].clone()).map_err(|e| OpError::Internal(e.to_string()))?;
            (p.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| t["name"].as_str().unwrap_or("Table").to_string()), p.description.clone().or_else(|| t["description"].as_str().map(str::to_string)), fields, "template", Some(tid.to_string()), t["pii_level"].as_str().map(str::to_string), "submissions".to_string(), None)
        }
        None => (p.name.clone().unwrap_or_default(), p.description.clone(), p.fields.clone(), "admin", None, None, p.kind.clone().unwrap_or_else(|| "submissions".into()), p.key_field.clone()),
    };
    let (table, fields) = create_table(&repo, NewTable { name: &name, description: description.as_deref(), fields, source, template_id: template_id.as_deref(), pii_level: pii.as_deref(), slug: None, id: None, kind: &kind, key_field: key_field.as_deref() }, Some(&principal.username)).await?;
    Ok(Json(json!({"table": table, "fields": fields})))
}

pub(crate) async fn get_table_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    let table = table_or_404(&repo, &id).await?;
    let fields = load_fields(&repo, &id).await?;
    let used = used_by(&repo, &id).await?;
    let count = count_records(&repo).await?.into_iter().find(|c| c.0 == id).map(|c| c.1).unwrap_or(0);
    let unmatched = unmatched(&repo, &id).await?;
    Ok(Json(json!({"table": table, "fields": fields, "used_by": used, "record_count": count, "unmatched": unmatched, "records_editable": RECORDS_EDITABLE, "can_purge": principal.role == "admin", "can_delete": can(&principal, "data_delete")})))
}

#[derive(Debug, Deserialize)]
pub(crate) struct PatchTablePayload {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    retention_days: Option<Option<i64>>,
    #[serde(default)]
    pii_level: Option<String>,
    #[serde(default)]
    consent_text: Option<String>,
    /// Optional field id or key for this table's unique key column.
    #[serde(default)]
    key_field: Option<String>,
}

pub(crate) async fn patch_table_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(p): Json<PatchTablePayload>) -> Result<Json<Value>, OpError> {
    let table = table_or_404(&repo, &id).await?;
    let name = p.name.as_deref().map(str::trim).unwrap_or(&table.name).to_string();
    if name.is_empty() || name.len() > 120 || name.chars().any(char::is_control) {
        return Err(OpError::Invalid("Table name must be 1-120 printable characters".into()));
    }
    let description = p.description.clone().or(table.description.clone()).filter(|d| !d.trim().is_empty());
    if description.as_ref().is_some_and(|d| d.len() > 1000) {
        return Err(OpError::Invalid("Description is too long".into()));
    }
    let retention = match p.retention_days { Some(v) => v.map(|d| d.clamp(1, 36500)), None => table.retention_days };
    let pii = p.pii_level.clone().unwrap_or(table.pii_level.clone());
    if !["none", "personal", "sensitive", "unknown"].contains(&pii.as_str()) {
        return Err(OpError::Invalid("Unknown privacy level".into()));
    }
    let consent_changed = p.consent_text.is_some() && p.consent_text != table.consent_text;
    let consent = if p.consent_text.is_some() { p.consent_text.clone().filter(|c| !c.trim().is_empty()) } else { table.consent_text.clone() };
    let consent_version = if consent_changed { table.consent_version + 1 } else { table.consent_version };
    tx(&repo, &[
        st("UPDATE data_tables SET name = ?1, description = ?2, retention_days = ?3, pii_level = ?4, consent_text = ?5, consent_version = ?6, updated_at = ?7 WHERE id = ?8",
            vec![DVal::t(&name), DVal::ot(description.as_deref()), DVal::oi(retention), DVal::t(&pii), DVal::ot(consent.as_deref()), DVal::i(consent_version), DVal::t(now()), DVal::t(&id)]),
        audit_stmt(Some(&principal.username), "table.settings", Some(&id), Some(&name), &json!({"from": {"name": table.name, "retention_days": table.retention_days, "pii_level": table.pii_level}, "to": {"name": name, "retention_days": retention, "pii_level": pii, "consent_changed": consent_changed}})),
    ]).await.map_err(|e| tx_err(e, "Table"))?;
    if let Some(key) = p.key_field.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let current = load_table(&repo, &id).await?.ok_or_else(|| OpError::Internal("table vanished".into()))?;
        directory::set_directory_key(&repo, &current, key, Some(&principal.username)).await?;
    }
    Ok(Json(json!({"table": load_table(&repo, &id).await?})))
}

pub(crate) async fn archive_table_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    let table = table_or_404(&repo, &id).await?;
    let used = used_by(&repo, &id).await?;
    tx(&repo, &[
        st("UPDATE data_tables SET archived_at = ?1, updated_at = ?1 WHERE id = ?2", vec![DVal::t(now()), DVal::t(&id)]),
        audit_stmt(Some(&principal.username), "table.archive", Some(&id), Some(&table.name), &json!({"used_by": used.len()})),
    ]).await.map_err(|e| tx_err(e, "Table"))?;
    crate::show_on_trigger::notify_table_changed(&repo, &id).await;
    Ok(Json(json!({"archived": true, "used_by": used})))
}

#[derive(Debug, Deserialize)]
pub(crate) struct PurgeTablePayload {
    #[serde(default)]
    confirm_name: String,
}

pub(crate) async fn request_table_deletion_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    let requested_at = directory::request_table_deletion(&repo, &id, Some(&principal.username), &principal.role).await?;
    crate::show_on_trigger::notify_table_changed(&repo, &id).await;
    Ok(Json(json!({"deletion_requested_at": requested_at, "grace_days": directory::TABLE_DELETE_GRACE_DAYS})))
}

pub(crate) async fn purge_table_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(body): Json<PurgeTablePayload>) -> Result<Json<Value>, OpError> {
    directory::purge_table(&repo, &id, &body.confirm_name, Some(&principal.username), &principal.role).await?;
    Ok(Json(json!({"deleted": true})))
}

pub(crate) async fn restore_table_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    let table = table_or_404(&repo, &id).await?;
    tx(&repo, &[
        st("UPDATE data_tables SET archived_at = NULL, deletion_requested_at = NULL, updated_at = ?1 WHERE id = ?2", vec![DVal::t(now()), DVal::t(&id)]),
        audit_stmt(Some(&principal.username), "table.restore", Some(&id), Some(&table.name), &json!({})),
    ]).await.map_err(|e| tx_err(e, "Table"))?;
    Ok(Json(json!({"archived": false})))
}

pub(crate) async fn add_field_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(input): Json<FieldInput>) -> Result<Json<Value>, OpError> {
    let table = table_or_404(&repo, &id).await?;
    let old = load_fields(&repo, &id).await?;
    if old.len() >= MAX_FIELDS {
        return Err(OpError::Invalid(format!("At most {MAX_FIELDS} fields")));
    }
    let taken: Vec<String> = old.iter().map(|f| f.key.clone()).collect();
    let position = input.position.unwrap_or(old.iter().map(|f| f.position).max().unwrap_or(-1) + 1);
    let field = build_field(&input, &taken, table.schema_version + 1, position).map_err(OpError::Invalid)?;
    let mut new_fields = old.clone();
    new_fields.push(field.clone());
    let version = commit_schema(&repo, &table, &old, new_fields, "field.add", Some(&principal.username), vec![]).await?;
    Ok(Json(json!({"field": field, "schema_version": version})))
}

pub(crate) async fn patch_field_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path((id, fid)): Path<(String, String)>, Json(input): Json<FieldInput>) -> Result<Json<Value>, OpError> {
    let table = table_or_404(&repo, &id).await?;
    let old = load_fields(&repo, &id).await?;
    let mut new_fields = old.clone();
    let field = new_fields.iter_mut().find(|f| f.id == fid).ok_or_else(|| OpError::NotFound("Field not found".into()))?;
    if input.field_type.as_deref().is_some_and(|t| t != field.field_type) {
        return Err(OpError::Invalid("Use Change type to convert a field".into()));
    }
    if let Some(label) = input.label.as_deref() {
        field.label = clean_label(label).map_err(OpError::Invalid)?; // rename = label only
    }
    if let Some(v) = input.required { field.required = v; }
    if let Some(v) = input.unique {
        if v && !field.unique {
            let values = field_values(&repo, &id, &field.key).await?;
            let mut hashes: Vec<String> = values.iter().filter(|(_, v, _)| !v.is_null()).map(|(_, v, _)| unique_hash(v)).collect();
            hashes.sort();
            let before = hashes.len();
            hashes.dedup();
            if hashes.len() != before {
                return Err(OpError::Conflict("Existing records already repeat values in this field".into()));
            }
        }
        field.unique = v;
    }
    if let Some(v) = input.pii { field.pii = v; }
    if let Some(p) = input.position { field.position = p; }
    if let Some(config) = input.config.as_ref() {
        let previous = field.config.clone();
        let mut cleaned = clean_field_config(&field.field_type, config).map_err(OpError::Invalid)?;
        keep_reporting_flag(&mut cleaned, &previous, Some(config));
        field.config = cleaned;
    }
    if let Some(default) = input.default.as_ref() {
        field.default = if is_blank(default) { None } else { Some(validate_value(field, default).map_err(OpError::Invalid)?) };
    }
    let field = field.clone();
    let mut extra = Vec::new();
    if field.unique && !old.iter().find(|f| f.id == fid).is_some_and(|f| f.unique) {
        for (record_id, v, _) in field_values(&repo, &id, &field.key).await? {
            if !v.is_null() {
                extra.push(st("INSERT INTO data_unique_keys (table_id, field_id, value_hash, record_id) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (table_id, field_id, value_hash) DO NOTHING", vec![DVal::t(&id), DVal::t(&fid), DVal::t(unique_hash(&v)), DVal::t(record_id)]));
            }
        }
    }
    if !field.unique {
        extra.push(st("DELETE FROM data_unique_keys WHERE table_id = ?1 AND field_id = ?2", vec![DVal::t(&id), DVal::t(&fid)]));
    }
    let version = commit_schema(&repo, &table, &old, new_fields, "field.update", Some(&principal.username), extra).await?;
    crate::show_on_trigger::notify_table_changed(&repo, &id).await;
    Ok(Json(json!({"field": field, "schema_version": version})))
}

async fn set_hidden(repo: &ClientRepository, principal: &crate::middleware::AuthenticatedPrincipal, id: &str, fid: &str, hide: bool) -> Result<Json<Value>, OpError> {
    let table = table_or_404(repo, id).await?;
    let old = load_fields(repo, id).await?;
    let mut new_fields = old.clone();
    let field = new_fields.iter_mut().find(|f| f.id == fid).ok_or_else(|| OpError::NotFound("Field not found".into()))?;
    field.hidden_in_version = if hide { Some(table.schema_version + 1) } else { None };
    let label = field.label.clone();
    let version = commit_schema(repo, &table, &old, new_fields, if hide { "field.hide" } else { "field.restore" }, Some(&principal.username), vec![]).await?;
    let used: Vec<Value> = used_by(repo, id).await?.into_iter().filter(|u| u["field_id"] == json!(fid)).collect();
    Ok(Json(json!({"field_id": fid, "label": label, "hidden": hide, "schema_version": version, "used_by": used})))
}

pub(crate) async fn hide_field_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path((id, fid)): Path<(String, String)>) -> Result<Json<Value>, OpError> {
    set_hidden(&repo, &principal, &id, &fid, true).await
}
pub(crate) async fn restore_field_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path((id, fid)): Path<(String, String)>) -> Result<Json<Value>, OpError> {
    set_hidden(&repo, &principal, &id, &fid, false).await
}

#[derive(Debug, Deserialize)]
pub(crate) struct ConvertPayload {
    #[serde(rename = "type")]
    field_type: String,
    #[serde(default)]
    config: Option<Value>,
}

fn conversion_note(failed: i64) -> &'static str {
    if failed == 0 {
        "Every existing value converts. The old field is removed, converted values replace the original column, and the storage key stays the same so layouts and table settings keep working."
    } else {
        "Some values do not convert. A new field is added with the new type and converted values are copied into it. The old field is hidden so values that do not convert are kept. Layouts, dropdowns, and the table key column follow the new field."
    }
}

async fn conversion(repo: &ClientRepository, id: &str, fid: &str, p: &ConvertPayload) -> Result<(TableRow, Vec<FieldSpec>, FieldSpec, FieldSpec, Vec<(String, Value, Map<String, Value>)>, Value), OpError> {
    let table = table_or_404(repo, id).await?;
    let fields = load_fields(repo, id).await?;
    let source = fields.iter().find(|f| f.id == fid).cloned().ok_or_else(|| OpError::NotFound("Field not found".into()))?;
    if source.field_type == p.field_type {
        return Err(OpError::Invalid("The field already has this type".into()));
    }
    let taken: Vec<String> = fields.iter().map(|f| f.key.clone()).collect();
    let mut target = FieldSpec {
        id: Uuid::new_v4().to_string(),
        key: unique_key(&format!("{}_{}", source.key, p.field_type), &taken),
        label: source.label.clone(),
        field_type: p.field_type.clone(),
        required: source.required,
        unique: source.unique,
        default: None,
        config: {
            let incoming = p.config.as_ref().unwrap_or(&source.config);
            let mut cleaned = clean_field_config(&p.field_type, incoming).map_err(OpError::Invalid)?;
            keep_reporting_flag(&mut cleaned, &source.config, p.config.as_ref());
            cleaned
        },
        pii: source.pii,
        position: source.position,
        added_in_version: table.schema_version + 1,
        hidden_in_version: None,
    };
    if let Some(default) = source.default.as_ref() {
        if let Ok(converted) = convert_value(default, &target) {
            if !converted.is_null() {
                target.default = Some(converted);
            }
        }
    }
    let values = field_values(repo, id, &source.key).await?;
    let (mut ok, mut failed, mut empty) = (0, 0, 0);
    let mut samples = Vec::new();
    for (_, v, _) in &values {
        match convert_value(v, &target) {
            Ok(Value::Null) => empty += 1,
            Ok(c) => {
                ok += 1;
                if samples.len() < 8 { samples.push(json!({"from": v, "to": c})); }
            }
            Err(e) => {
                failed += 1;
                if samples.iter().filter(|s| s.get("error").is_some()).count() < 5 { samples.push(json!({"from": v, "error": e})); }
            }
        }
    }
    // A clean conversion can reuse the original key once the old field is gone.
    if failed == 0 {
        target.key = source.key.clone();
    }
    let preview = json!({"from_type": source.field_type, "to_type": target.field_type, "total": values.len(), "converted": ok, "failed": failed, "empty": empty, "samples": samples,
        "key": target.key, "note": conversion_note(failed)});
    Ok((table, fields, source, target, values, preview))
}

pub(crate) async fn convert_preview_handler(State(repo): State<ClientRepository>, Path((id, fid)): Path<(String, String)>, Json(p): Json<ConvertPayload>) -> Result<Json<Value>, OpError> {
    let (_, _, _, _, _, preview) = conversion(&repo, &id, &fid, &p).await?;
    Ok(Json(preview))
}

pub(crate) async fn convert_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path((id, fid)): Path<(String, String)>, Json(p): Json<ConvertPayload>) -> Result<Json<Value>, OpError> {
    Ok(Json(convert_field(&repo, Some(&principal.username), &id, &fid, &p).await?))
}

/// Convert a field's type. A clean conversion (no failed values) removes the old
/// field and keeps the original storage key. Partial failures keep the old field
/// hidden so unconvertible values are not lost.
pub(crate) async fn convert_field(repo: &ClientRepository, actor: Option<&str>, id: &str, fid: &str, p: &ConvertPayload) -> Result<Value, OpError> {
    let (table, old, source, target, values, preview) = conversion(repo, id, fid, p).await?;
    let failed = preview["failed"].as_i64().unwrap_or(0);
    let clean = failed == 0;
    if target.unique {
        let mut hashes: Vec<String> = Vec::new();
        for (_, v, _) in &values {
            if let Ok(c) = convert_value(v, &target) {
                if !c.is_null() {
                    hashes.push(unique_hash(&c));
                }
            }
        }
        hashes.sort();
        let before = hashes.len();
        hashes.dedup();
        if hashes.len() != before {
            return Err(OpError::Conflict("Converted values would repeat in this unique field".into()));
        }
    }
    let mut new_fields = old.clone();
    if clean {
        new_fields.retain(|f| f.id != source.id);
    } else {
        for f in new_fields.iter_mut() {
            if f.id == source.id {
                f.hidden_in_version = Some(table.schema_version + 1);
            }
        }
    }
    new_fields.push(target.clone());
    let mut extra = Vec::new();
    for (record_id, v, mut map) in values {
        match convert_value(&v, &target) {
            Ok(c) => {
                if c.is_null() {
                    if clean {
                        map.remove(&source.key);
                    }
                } else {
                    map.insert(target.key.clone(), c);
                    if clean && target.key != source.key {
                        map.remove(&source.key);
                    }
                }
                extra.push(st("UPDATE data_records SET values_json = ?1 WHERE id = ?2", vec![DVal::t(Value::Object(map).to_string()), DVal::t(record_id)]));
            }
            Err(_) => {}
        }
    }
    extra.push(st("DELETE FROM data_unique_keys WHERE table_id = ?1 AND field_id = ?2", vec![DVal::t(id), DVal::t(&source.id)]));
    if target.unique {
        let live = q(repo, "SELECT id, values_json FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL", &[DVal::t(id)]).await?;
        for row in live {
            let Some(map) = row[1].text().and_then(|s| serde_json::from_str::<Map<String, Value>>(&s).ok()) else { continue };
            let Some(raw) = map.get(&source.key) else { continue };
            if let Ok(c) = convert_value(raw, &target) {
                if !c.is_null() {
                    extra.push(st(
                        "INSERT INTO data_unique_keys (table_id, field_id, value_hash, record_id) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (table_id, field_id, value_hash) DO NOTHING",
                        vec![DVal::t(id), DVal::t(&target.id), DVal::t(unique_hash(&c)), DVal::t(row[0].s())],
                    ));
                }
            }
        }
    }
    if table.key_field_id.as_deref() == Some(source.id.as_str()) {
        extra.push(st("UPDATE data_tables SET key_field_id = ?1 WHERE id = ?2", vec![DVal::t(&target.id), DVal::t(id)]));
    }
    extra.push(st("UPDATE layout_field_bindings SET field_id = ?1 WHERE table_id = ?2 AND field_id = ?3", vec![DVal::t(&target.id), DVal::t(id), DVal::t(&source.id)]));
    extra.push(st(
        "UPDATE data_report_events SET field_id = ?1, field_key = ?2 WHERE table_id = ?3 AND field_id = ?4",
        vec![DVal::t(&target.id), DVal::t(&target.key), DVal::t(id), DVal::t(&source.id)],
    ));
    let version = commit_schema(repo, &table, &old, new_fields, "field.convert", actor, extra).await?;
    rebind_converted_field(repo, id, &source.id, &target.id, &source.key, &target.key).await?;
    Ok(json!({
        "field": target,
        "hidden_field_id": if clean { Value::Null } else { json!(source.id) },
        "removed_field_id": if clean { json!(source.id) } else { Value::Null },
        "schema_version": version,
        "preview": preview
    }))
}

fn prop_table_matches(props: &Value, key: &str, table_id: &str) -> bool {
    props.get(key).and_then(Value::as_str).map(str::trim) == Some(table_id)
}

fn rebind_string(value: &mut Value, from: &str, to: &str) -> bool {
    if value.as_str() == Some(from) {
        *value = json!(to);
        true
    } else {
        false
    }
}

fn rebind_string_list(value: &mut Value, from: &str, to: &str) -> bool {
    let Some(items) = value.as_array_mut() else { return false };
    let mut changed = false;
    for item in items {
        changed |= rebind_string(item, from, to);
    }
    changed
}

fn rebind_object_values(value: &mut Value, from: &str, to: &str) -> bool {
    let Some(map) = value.as_object_mut() else { return false };
    let mut changed = false;
    for item in map.values_mut() {
        changed |= rebind_string(item, from, to);
    }
    changed
}

fn rebind_object_keys(value: &mut Value, from: &str, to: &str) -> bool {
    let Some(map) = value.as_object_mut() else { return false };
    if from == to {
        return false;
    }
    if let Some(item) = map.remove(from) {
        map.entry(to.to_owned()).or_insert(item);
        true
    } else {
        false
    }
}

/// Rewrite one widget's field-id and table-column references after a conversion.
fn rebind_widget_props(props: &mut Value, table_id: &str, from_id: &str, to_id: &str, from_key: &str, to_key: &str) -> bool {
    let Some(map) = props.as_object_mut() else { return false };
    let mut changed = false;
    if let Some(v) = map.get_mut("data_field_id") {
        changed |= rebind_string(v, from_id, to_id);
    }
    if let Some(dest) = map.get_mut("dest_fields") {
        changed |= rebind_object_values(dest, from_id, to_id);
    }
    if let Some(attrs) = map.get_mut("attribute_fields") {
        changed |= rebind_object_values(attrs, from_id, to_id);
    }
    let snapshot = Value::Object(map.clone());
    if from_key != to_key {
        if prop_table_matches(&snapshot, "options_table_id", table_id) {
            for key in ["options_value_key", "options_label_key", "options_filled_key"] {
                if let Some(v) = map.get_mut(key) {
                    changed |= rebind_string(v, from_key, to_key);
                }
            }
        }
        if prop_table_matches(&snapshot, "lookup_table_id", table_id) {
            if let Some(v) = map.get_mut("label_key") {
                changed |= rebind_string(v, from_key, to_key);
            }
            if let Some(v) = map.get_mut("lookup_filter_key") {
                changed |= rebind_string(v, from_key, to_key);
            }
            for key in ["search_keys", "display_keys"] {
                if let Some(v) = map.get_mut(key) {
                    changed |= rebind_string_list(v, from_key, to_key);
                }
            }
            if let Some(v) = map.get_mut("fill_map") {
                changed |= rebind_object_values(v, from_key, to_key);
            }
        }
        if prop_table_matches(&snapshot, "open_table_id", table_id) {
            for key in ["open_name_key", "device_key", "name_key"] {
                if let Some(v) = map.get_mut(key) {
                    changed |= rebind_string(v, from_key, to_key);
                }
            }
        }
        if prop_table_matches(&snapshot, "directory_table_id", table_id) {
            if let Some(v) = map.get_mut("device_name_key") {
                changed |= rebind_string(v, from_key, to_key);
            }
            if let Some(v) = map.get_mut("show_keys") {
                changed |= rebind_string_list(v, from_key, to_key);
            }
        }
        if prop_table_matches(&snapshot, "display_table_id", table_id) {
            if let Some(v) = map.get_mut("display_filter_key") {
                changed |= rebind_string(v, from_key, to_key);
            }
            if let Some(v) = map.get_mut("display_columns") {
                changed |= rebind_string_list(v, from_key, to_key);
            }
            if let Some(v) = map.get_mut("display_editable_columns") {
                changed |= rebind_string_list(v, from_key, to_key);
            }
            if let Some(v) = map.get_mut("display_required_columns") {
                changed |= rebind_string_list(v, from_key, to_key);
            }
            if let Some(v) = map.get_mut("display_datetime_formats") {
                changed |= rebind_object_keys(v, from_key, to_key);
            }
            if let Some(v) = map.get_mut("display_datetime_custom") {
                changed |= rebind_object_keys(v, from_key, to_key);
            }
        }
    }
    changed
}

fn rebind_row_update(update: &mut RowUpdate, from_key: &str, to_key: &str) -> bool {
    if from_key == to_key {
        return false;
    }
    let mut changed = false;
    if update.match_key == from_key {
        update.match_key = to_key.to_string();
        changed = true;
    }
    if update.guard_key == from_key {
        update.guard_key = to_key.to_string();
        changed = true;
    }
    if update.stamp_key == from_key {
        update.stamp_key = to_key.to_string();
        changed = true;
    }
    for key in update.clear_keys.iter_mut() {
        if key == from_key {
            *key = to_key.to_string();
            changed = true;
        }
    }
    if let Some(value) = update.set_values.remove(from_key) {
        update.set_values.entry(to_key.to_string()).or_insert(value);
        changed = true;
    }
    changed
}

fn rebind_capture(capture: &mut Value, table_id: &str, from_id: &str, to_id: &str, from_key: &str, to_key: &str) -> bool {
    let mut changed = false;
    let matches_table = capture.get("table_id").and_then(Value::as_str) == Some(table_id);
    if matches_table {
        if let Some(fields) = capture.get_mut("fields").and_then(Value::as_array_mut) {
            for field in fields {
                if field.get("id").and_then(Value::as_str) == Some(from_id) {
                    field["id"] = json!(to_id);
                    changed = true;
                }
                if from_key != to_key && field.get("key").and_then(Value::as_str) == Some(from_key) {
                    field["key"] = json!(to_key);
                    changed = true;
                }
                if let Some(config) = field.get_mut("config") {
                    changed |= rebind_field_config(config, table_id, from_key, to_key);
                }
            }
        }
        if from_key != to_key {
            if let Some(keys) = capture.get_mut("widget_keys").and_then(Value::as_object_mut) {
                for value in keys.values_mut() {
                    changed |= rebind_string(value, from_key, to_key);
                }
            }
            if let Some(update) = capture.get_mut("row_update") {
                for key in ["match_key", "guard_key", "stamp_key"] {
                    if let Some(v) = update.get_mut(key) {
                        changed |= rebind_string(v, from_key, to_key);
                    }
                }
                if let Some(v) = update.get_mut("clear_keys") {
                    changed |= rebind_string_list(v, from_key, to_key);
                }
                if let Some(map) = update.get_mut("set_values").and_then(Value::as_object_mut) {
                    if let Some(value) = map.remove(from_key) {
                        map.entry(to_key.to_string()).or_insert(value);
                        changed = true;
                    }
                }
            }
        }
    }
    if let Some(destinations) = capture.get_mut("destinations").and_then(Value::as_array_mut) {
        for dest in destinations {
            changed |= rebind_capture(dest, table_id, from_id, to_id, from_key, to_key);
        }
    }
    changed
}

fn rebind_field_config(config: &mut Value, table_id: &str, from_key: &str, to_key: &str) -> bool {
    if from_key == to_key {
        return false;
    }
    let snapshot = config.clone();
    let Some(map) = config.as_object_mut() else { return false };
    let mut changed = false;
    if prop_table_matches(&snapshot, "open_table_id", table_id) {
        if let Some(v) = map.get_mut("open_name_key") {
            changed |= rebind_string(v, from_key, to_key);
        }
    }
    if prop_table_matches(&snapshot, "lookup_table_id", table_id) {
        if let Some(v) = map.get_mut("label_key") {
            changed |= rebind_string(v, from_key, to_key);
        }
        if let Some(v) = map.get_mut("lookup_filter_key") {
            changed |= rebind_string(v, from_key, to_key);
        }
        for key in ["search_keys", "display_keys"] {
            if let Some(v) = map.get_mut(key) {
                changed |= rebind_string_list(v, from_key, to_key);
            }
        }
        if let Some(v) = map.get_mut("fill_map") {
            changed |= rebind_object_values(v, from_key, to_key);
        }
    }
    changed
}

fn rebind_snapshot(snapshot: &mut Value, table_id: &str, from_id: &str, to_id: &str, from_key: &str, to_key: &str) -> bool {
    let mut changed = false;
    if let Some(widgets) = snapshot.get_mut("widgets").and_then(Value::as_array_mut) {
        for widget in widgets {
            if let Some(props) = widget.get_mut("props") {
                changed |= rebind_widget_props(props, table_id, from_id, to_id, from_key, to_key);
            }
        }
    }
    if let Some(capture) = snapshot.get_mut("data_capture") {
        changed |= rebind_capture(capture, table_id, from_id, to_id, from_key, to_key);
    }
    changed
}

/// Point every layout, published snapshot, binding and field config that used the
/// converted field at the replacement id/key. Dropdowns and lookup widgets can
/// name a table without a `layout_field_bindings` row, so every layout is scanned.
async fn rebind_converted_field(repo: &ClientRepository, table_id: &str, from_id: &str, to_id: &str, from_key: &str, to_key: &str) -> Result<(), String> {
    let layout_ids = q(repo, "SELECT id FROM layouts", &[]).await?;
    let mut known: Vec<String> = Vec::new();
    for row in layout_ids {
        let layout_id = row[0].s();
        known.push(layout_id.clone());
        let Some(mut layout) = repo.get_layout(&layout_id).await? else { continue };
        let mut changed = false;
        for widget in layout.widgets.iter_mut() {
            changed |= rebind_widget_props(&mut widget.props, table_id, from_id, to_id, from_key, to_key);
        }
        if let Some(capture) = layout.data_capture.as_mut() {
            changed |= rebind_capture(capture, table_id, from_id, to_id, from_key, to_key);
        }
        if changed {
            layout.updated_at = now();
            repo.save_layout(&layout).await?;
            sync_layout_bindings(repo, &layout).await?;
        }
        if let Some(mut binding) = get_binding(repo, &layout.id).await? {
            if binding.table_id.as_deref() == Some(table_id) {
                if let Some(update) = binding.row_update.as_mut() {
                    if rebind_row_update(update, from_key, to_key) {
                        set_binding(repo, &layout.id, &binding).await?;
                    }
                }
            }
        }
        if let Some((revision, mut snapshot)) = revision_snapshot(repo, &layout.id, None).await? {
            if rebind_snapshot(&mut snapshot, table_id, from_id, to_id, from_key, to_key) {
                x(repo, "UPDATE layout_revisions SET snapshot = ?1 WHERE layout_id = ?2 AND revision = ?3", &[DVal::t(snapshot.to_string()), DVal::t(&layout.id), DVal::i(revision)]).await?;
            }
        }
    }
    // Layouts that exist only as published revisions (no current row) still need
    // their live kiosk snapshot rebound.
    let published = q(repo, "SELECT DISTINCT layout_id FROM layout_revisions", &[]).await?;
    for row in published {
        let layout_id = row[0].s();
        if known.iter().any(|id| id == &layout_id) {
            continue;
        }
        if let Some((revision, mut snapshot)) = revision_snapshot(repo, &layout_id, None).await? {
            if rebind_snapshot(&mut snapshot, table_id, from_id, to_id, from_key, to_key) {
                x(repo, "UPDATE layout_revisions SET snapshot = ?1 WHERE layout_id = ?2 AND revision = ?3", &[DVal::t(snapshot.to_string()), DVal::t(&layout_id), DVal::i(revision)]).await?;
            }
        }
    }
    let fields = q(repo, "SELECT id, table_id, config_json FROM data_fields", &[]).await?;
    for row in fields {
        let Some(mut config) = row[2].text().and_then(|s| serde_json::from_str::<Value>(&s).ok()) else { continue };
        if rebind_field_config(&mut config, table_id, from_key, to_key) {
            x(repo, "UPDATE data_fields SET config_json = ?1 WHERE id = ?2", &[DVal::t(config.to_string()), DVal::t(row[0].s())]).await?;
        }
    }
    Ok(())
}

pub(crate) async fn versions_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    table_or_404(&repo, &id).await?;
    let rows = q(&repo, "SELECT version, change_json, created_at, created_by FROM data_table_versions WHERE table_id = ?1 ORDER BY version DESC LIMIT 500", &[DVal::t(&id)]).await?;
    let versions: Vec<Value> = rows.iter().map(|r| json!({"version": r[0].int(), "changes": r[1].text().and_then(|s| serde_json::from_str::<Value>(&s).ok()), "created_at": r[2].text(), "created_by": r[3].text()})).collect();
    Ok(Json(json!({"versions": versions})))
}

#[derive(Debug, Deserialize)]
pub(crate) struct DiffQuery {
    #[serde(default)]
    from: Option<i64>,
}

pub(crate) async fn version_diff_handler(State(repo): State<ClientRepository>, Path((id, version)): Path<(String, i64)>, Query(dq): Query<DiffQuery>) -> Result<Json<Value>, OpError> {
    table_or_404(&repo, &id).await?;
    let from = dq.from.unwrap_or(version - 1);
    let new = version_fields(&repo, &id, version).await?.ok_or_else(|| OpError::NotFound("Version not found".into()))?;
    let old = if from >= 1 { version_fields(&repo, &id, from).await?.unwrap_or_default() } else { vec![] };
    Ok(Json(json!({"from": from, "to": version, "changes": diff_fields(&old, &new), "fields": new})))
}

pub(crate) async fn history_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    table_or_404(&repo, &id).await?;
    let rows = q(&repo, "SELECT at, actor, action, target, detail_json FROM data_audit WHERE table_id = ?1 ORDER BY at DESC LIMIT 500", &[DVal::t(&id)]).await?;
    let entries: Vec<Value> = rows.iter().map(|r| json!({"at": r[0].text(), "actor": r[1].text(), "action": r[2].text(), "target": r[3].text(), "detail": r[4].text().and_then(|s| serde_json::from_str::<Value>(&s).ok())})).collect();
    Ok(Json(json!({"history": entries})))
}

pub(crate) async fn used_by_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    table_or_404(&repo, &id).await?;
    Ok(Json(json!({"used_by": used_by(&repo, &id).await?})))
}

pub(crate) async fn records_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Query(query): Query<RecordQuery>) -> Result<Json<Value>, OpError> {
    table_or_404(&repo, &id).await?;
    let limit = query.limit.unwrap_or(100).clamp(1, MAX_PAGE);
    let fields = load_fields(&repo, &id).await?;
    let (mut records, next) = list_records(&repo, &id, &query, &fields, limit).await?;
    let ids: Vec<String> = records.iter().filter_map(|r| r["id"].as_str().map(str::to_string)).collect();
    let mut deliveries = crate::destinations::deliveries_for(&repo, &ids).await;
    for r in records.iter_mut() {
        if let Some(list) = r["id"].as_str().and_then(|i| deliveries.remove(i)) { r["deliveries"] = Value::Array(list); }
    }
    let masked = !can(&principal, "data_pii_view");
    if masked {
        for r in records.iter_mut() {
            mask_pii(r, &fields);
        }
    }
    if masked && fields.iter().any(|f| f.pii) {
        let _ = tx(&repo, &[audit_stmt(Some(&principal.username), "records.view_masked", Some(&id), None, &json!({"count": records.len()}))]).await;
    } else if fields.iter().any(|f| f.pii) {
        let _ = tx(&repo, &[audit_stmt(Some(&principal.username), "records.view_pii", Some(&id), None, &json!({"count": records.len()}))]).await;
    }
    Ok(Json(json!({"records": records, "next": next, "pii_masked": masked})))
}

#[derive(Debug, Deserialize)]
pub(crate) struct DeleteRecordsPayload {
    ids: Vec<String>,
}

pub(crate) async fn delete_records_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(p): Json<DeleteRecordsPayload>) -> Result<Json<Value>, OpError> {
    table_or_404(&repo, &id).await?;
    if p.ids.is_empty() || p.ids.len() > 1000 || p.ids.iter().any(|r| r.is_empty() || r.len() > 64) {
        return Err(OpError::Invalid("Send 1-1000 record ids".into()));
    }
    let at = now();
    let mut statements = Vec::new();
    for rid in &p.ids {
        statements.push(st("UPDATE data_records SET deleted_at = ?1 WHERE id = ?2 AND table_id = ?3 AND deleted_at IS NULL", vec![DVal::t(&at), DVal::t(rid), DVal::t(&id)]));
        statements.push(st("DELETE FROM data_unique_keys WHERE record_id = ?1", vec![DVal::t(rid)]));
    }
    statements.push(audit_stmt(Some(&principal.username), "records.delete", Some(&id), None, &json!({"ids": p.ids})));
    let counts = tx(&repo, &statements).await.map_err(|e| tx_err(e, "Records"))?;
    let deleted: u64 = counts.iter().step_by(2).take(p.ids.len()).sum();
    crate::show_on_trigger::notify_table_changed(&repo, &id).await;
    Ok(Json(json!({"deleted": deleted})))
}

#[derive(Debug, Deserialize)]
pub(crate) struct RecordBody {
    #[serde(default)]
    values: Map<String, Value>,
}

pub(crate) async fn create_record_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(body): Json<RecordBody>) -> Result<Json<Value>, OpError> {
    let mask = !can(&principal, "data_pii_view");
    let mut record = directory::save_directory_record(&repo, &id, None, body.values, false, Some(&principal.username)).await?;
    if mask {
        let fields = load_fields(&repo, &id).await?;
        mask_pii(&mut record, &fields);
    }
    Ok(Json(json!({"record": record})))
}

pub(crate) async fn update_record_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path((id, record_id)): Path<(String, String)>, Json(body): Json<RecordBody>) -> Result<Json<Value>, OpError> {
    let mask = !can(&principal, "data_pii_view");
    let mut record = directory::save_directory_record(&repo, &id, Some(&record_id), body.values, mask, Some(&principal.username)).await?;
    if mask {
        let fields = load_fields(&repo, &id).await?;
        mask_pii(&mut record, &fields);
    }
    Ok(Json(json!({"record": record})))
}

pub(crate) async fn import_preview_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(body): Json<directory::ImportPayload>) -> Result<Json<Value>, OpError> {
    let mask = !can(&principal, "data_pii_view");
    Ok(Json(directory::preview_import(&repo, &id, &body, mask).await?))
}

pub(crate) async fn import_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(body): Json<directory::ImportPayload>) -> Result<Json<Value>, OpError> {
    let mut summary = directory::commit_import(&repo, &id, &body, Some(&principal.username)).await?;
    if !can(&principal, "data_pii_view") {
        if let Some(samples) = summary.get_mut("samples").and_then(Value::as_object_mut) {
            let fields = load_fields(&repo, &id).await.unwrap_or_default();
            for bucket in ["adds", "updates"] {
                if let Some(rows) = samples.get_mut(bucket).and_then(Value::as_array_mut) {
                    for row in rows {
                        if let Some(values) = row.get_mut("values") {
                            let mut wrapped = json!({"values": values.clone()});
                            mask_pii(&mut wrapped, &fields);
                            *values = wrapped.get("values").cloned().unwrap_or(Value::Null);
                        }
                    }
                }
            }
        }
    }
    Ok(Json(summary))
}

pub(crate) async fn unmatched_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    table_or_404(&repo, &id).await?;
    Ok(Json(json!({"unmatched": unmatched(&repo, &id).await?})))
}

#[derive(Debug, Deserialize)]
pub(crate) struct PromotePayload {
    key: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default, rename = "type")]
    field_type: Option<String>,
    #[serde(default)]
    config: Option<Value>,
}

pub(crate) async fn promote_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(p): Json<PromotePayload>) -> Result<Json<Value>, OpError> {
    let table = table_or_404(&repo, &id).await?;
    let found = unmatched(&repo, &id).await?.into_iter().find(|u| u["key"] == json!(p.key)).ok_or_else(|| OpError::NotFound("No unmatched data under that key".into()))?;
    let old = load_fields(&repo, &id).await?;
    let taken: Vec<String> = old.iter().map(|f| f.key.clone()).collect();
    let field_type = p.field_type.clone().unwrap_or_else(|| found["inferred_type"].as_str().unwrap_or("text").to_string());
    let input = FieldInput {
        label: Some(p.label.clone().filter(|l| !l.trim().is_empty()).unwrap_or_else(|| found["suggested_label"].as_str().unwrap_or(&p.key).to_string())),
        field_type: Some(field_type),
        key: Some(p.key.clone()),
        config: Some(p.config.clone().unwrap_or_else(|| found["config"].clone())),
        ..Default::default()
    };
    let field = build_field(&input, &taken, table.schema_version + 1, old.iter().map(|f| f.position).max().unwrap_or(-1) + 1).map_err(OpError::Invalid)?;
    let (extra, moved, kept) = backfill_statements(&repo, &id, &p.key, &field).await?;
    let mut new_fields = old.clone();
    new_fields.push(field.clone());
    let version = commit_schema(&repo, &table, &old, new_fields, "unmatched.promote", Some(&principal.username), extra).await?;
    Ok(Json(json!({"field": field, "schema_version": version, "moved": moved, "kept_unmatched": kept})))
}

pub(crate) async fn export_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Query(query): Query<RecordQuery>) -> Result<Response, OpError> {
    let table = table_or_404(&repo, &id).await?;
    let fields = load_fields(&repo, &id).await?;
    let mask = !can(&principal, "data_pii_view");
    let csv = export_csv(&repo, &table, &fields, query.include_hidden.unwrap_or(false), mask).await?;
    let _ = tx(&repo, &[audit_stmt(Some(&principal.username), "records.export", Some(&id), Some(&table.name), &json!({"bytes": csv.len(), "pii_masked": mask}))]).await;
    let filename = format!("{}-{}.csv", table.slug, Utc::now().format("%Y%m%d-%H%M%S"));
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (axum::http::header::CONTENT_DISPOSITION, format!("attachment; filename=\"{filename}\"")),
        ],
        format!("\u{feff}{csv}"),
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
pub(crate) struct FromLayoutPayload {
    layout_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    widget_ids: Option<Vec<String>>,
}

fn field_input_for_widget(widget: &crate::models::Widget) -> Option<FieldInput> {
    let t = widget_type_name(widget);
    if !FORM_WIDGETS.contains(&t.as_str()) {
        return None;
    }
    let label = widget.props.get("label").and_then(Value::as_str).filter(|l| !l.trim().is_empty()).unwrap_or(&t).to_string();
    let options: Vec<Value> = widget.props.get("options").and_then(Value::as_array).cloned().unwrap_or_default();
    let (field_type, config) = match t.as_str() {
        "checkbox" => ("bool", json!({})),
        "checkbox-list" => ("multiselect", json!({"options": options})),
        "dropdown" | "radio" => ("select", json!({"options": options})),
        // The search box is bound like a text box: the column stores the display
        // name (picked or typed). Lookup settings stay on the widget. Email and
        // other attributes are saved only by the fields they are mapped to.
        "directory-person" => ("text", json!({})),
        _ if widget.props.get("multiline").and_then(Value::as_bool) == Some(true) => ("long_text", json!({})),
        _ => ("text", json!({"fill_from": widget.props.get("fill_from").and_then(Value::as_str).unwrap_or("none")})),
    };
    Some(FieldInput { label: Some(label.chars().take(MAX_LABEL_LEN).collect()), field_type: Some(field_type.into()), config: Some(config), ..Default::default() })
}

pub(crate) async fn from_layout_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Json(p): Json<FromLayoutPayload>) -> Result<Json<Value>, OpError> {
    let mut layout = repo.get_layout(&p.layout_id).await?.ok_or_else(|| OpError::NotFound("Layout not found".into()))?;
    let mut picked: Vec<(String, FieldInput)> = Vec::new();
    for w in &layout.widgets {
        if p.widget_ids.as_ref().is_some_and(|ids| !ids.contains(&w.id)) || widget_field_id(w).is_some() {
            continue;
        }
        if let Some(input) = field_input_for_widget(w) {
            picked.push((w.id.clone(), input));
        }
    }
    if picked.is_empty() {
        return Err(OpError::Invalid("This layout has no unbound form widgets".into()));
    }
    let name = p.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| format!("{} data", layout.name));
    let (table, fields) = create_table(&repo, NewTable { name: &name, description: Some("Created from a form layout."), fields: picked.iter().map(|(_, f)| f.clone()).collect(), source: "layout", template_id: None, pii_level: None, slug: None, id: None, kind: "submissions", key_field: None }, Some(&principal.username)).await?;
    for ((widget_id, _), field) in picked.iter().zip(fields.iter()) {
        if let Some(w) = layout.widgets.iter_mut().find(|w| &w.id == widget_id) {
            w.props["data_field_id"] = json!(field.id);
        }
    }
    layout.interactive = true;
    layout.updated_at = now();
    repo.save_layout(&layout).await?;
    let mut binding = get_binding(&repo, &layout.id).await?.unwrap_or_default();
    binding.table_id = Some(table.id.clone());
    set_binding(&repo, &layout.id, &binding).await?;
    sync_layout_bindings(&repo, &layout).await?;
    Ok(Json(json!({"table": table, "fields": fields, "layout": layout, "binding": binding})))
}

#[derive(Debug, Deserialize, Default)]
pub(crate) struct FormLayoutPayload {
    #[serde(default)]
    name: Option<String>,
}

pub(crate) async fn form_layout_handler(State(repo): State<ClientRepository>, Path(id): Path<String>, Json(p): Json<FormLayoutPayload>) -> Result<Json<Value>, OpError> {
    let table = table_or_404(&repo, &id).await?;
    let fields = load_fields(&repo, &id).await?;
    let layout_id = Uuid::new_v4().to_string();
    let name = p.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| format!("{} form", table.name));
    let mut layout: crate::models::Layout = serde_json::from_value(form_layout_for(&table, &fields, &layout_id, &name)).map_err(|e| OpError::Internal(e.to_string()))?;
    crate::layout_normalize::normalize_layout(&mut layout);
    repo.save_layout(&layout).await?;
    let binding = LayoutBinding { table_id: Some(table.id.clone()), thank_you_message: Some("Thank you!".into()), thank_you_seconds: Some(4), idle_seconds: Some(60), consent_text: None, esign: None, destinations: None, multi: false, google: None, row_update: None };
    set_binding(&repo, &layout.id, &binding).await?;
    sync_layout_bindings(&repo, &layout).await?;
    Ok(Json(json!({"layout": layout, "binding": binding})))
}

pub(crate) async fn legacy_sync_handler(State(repo): State<ClientRepository>) -> Result<Json<Value>, OpError> {
    Ok(Json(sync_legacy(&repo).await?))
}

pub(crate) async fn get_binding_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    let layout = repo.get_layout(&id).await?.ok_or_else(|| OpError::NotFound("Layout not found".into()))?;
    let binding = get_binding(&repo, &id).await?;
    let esign_mode = crate::esign_bridge::esign_mode();
    let esign_enabled = esign_mode != "off";
    let google = crate::destinations::google_status(&repo).await;
    let Some(b) = binding.clone() else {
        let (errors, warnings, _) = binding_report(&repo, &layout).await?;
        return Ok(Json(json!({"binding": null, "destinations": ["data"], "table": null, "fields": [], "errors": errors, "warnings": warnings, "esign_enabled": esign_enabled, "esign_mode": esign_mode, "google": google, "data": {"table": null, "fields": [], "errors": [], "warnings": []}, "esign": null})));
    };
    let parts = destination_parts(&repo, &layout, &b).await?;
    let (table, table_fields) = match &parts.data { Some((t, f)) => (json!(t), json!(f)), None => (Value::Null, json!([])) };
    let (form, esign_fields) = match &parts.esign_bridge {
        Some(bf) => (json!({"id": bf.id, "name": bf.name, "version": bf.version, "via": "bridge"}), json!(bf.fields)),
        None => (Value::Null, json!([])),
    };
    let mut errors = parts.data_errors.clone();
    errors.extend(parts.esign_errors.clone());
    errors.extend(parts.google_errors.clone());
    let mut warnings = parts.data_warnings.clone();
    for w in parts.esign_warnings.iter().chain(&parts.google_warnings) { if !warnings.contains(w) { warnings.push(w.clone()); } }
    // Older editor panels read these: the primary table or form.
    let legacy_fields = if parts.data.is_some() { table_fields.clone() } else { esign_fields.clone() };
    Ok(Json(json!({
        "binding": binding, "destinations": parts.dests, "table": table, "esign_form": form, "fields": legacy_fields,
        "errors": errors, "warnings": warnings, "esign_enabled": esign_enabled, "esign_mode": esign_mode, "google": google,
        "data": {"table": table, "fields": table_fields, "errors": parts.data_errors, "warnings": parts.data_warnings},
        "esign": {"form": form, "fields": esign_fields, "errors": parts.esign_errors, "warnings": parts.esign_warnings},
        "google_report": {"errors": parts.google_errors, "warnings": parts.google_warnings},
    })))
}

pub(crate) async fn put_binding_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, Json(binding): Json<LayoutBinding>) -> Result<Json<Value>, OpError> {
    let layout = repo.get_layout(&id).await?.ok_or_else(|| OpError::NotFound("Layout not found".into()))?;
    let mut binding = binding.clean().map_err(OpError::Invalid)?;
    if let Some(eb) = binding.esign.take() {
        binding.esign = Some(if crate::esign_bridge::mode_active() {
            crate::esign_bridge::clean_binding(&repo, eb).await.map_err(OpError::Invalid)?
        } else {
            return Err(OpError::Invalid("Turn on the E-sign bridge add-on and pair it with an e-sign server (System > Add-ons) to send entries to a form".into()));
        });
    }
    if let Some(tid) = binding.table_id.as_deref() {
        table_or_404(&repo, tid).await?;
    }
    set_binding(&repo, &id, &binding).await?;
    sync_layout_bindings(&repo, &layout).await?;
    let _ = tx(&repo, &[audit_stmt(Some(&principal.username), "layout.binding", binding.table_id.as_deref(), Some(&id), &json!({"layout": layout.name, "destinations": binding.effective_destinations()}))]).await;
    get_binding_handler(State(repo), Path(id)).await
}

pub(crate) async fn submit_handler(
    State(repo): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    conn: Option<Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    Json(p): Json<SubmitPayload>,
) -> Response {
    let unauthorized = |msg: &str| (StatusCode::UNAUTHORIZED, Json(json!({"error": msg}))).into_response();
    if p.client_id.is_empty() || p.client_id.len() > 128 || p.client_id.chars().any(char::is_control) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid client_id"}))).into_response();
    }
    let capability = headers.get("X-SCREENTRA-PLAYER-CAPABILITY").and_then(|v| v.to_str().ok());
    let verified = match capability {
        Some(token) => {
            if !auth.verify_player_capability(token, &p.client_id, p.display_index) {
                return unauthorized("invalid player capability");
            }
            true
        }
        None => {
            if crate::api::require_client_or_admin_for_data(&repo, &auth, &p.client_id, &headers).await.is_err() {
                return unauthorized("player capability required");
            }
            true
        }
    };
    let address = crate::auth::client_ip(&headers, conn.as_ref().map(|info| info.0 .0.ip()));
    let layout_id = p.layout_id.clone();
    let client_id = p.client_id.clone();
    match submit_record(&repo, p, verified, Some(&address)).await {
        Ok(SubmitOutcome::Saved(mut v)) => {
            // Record is already saved. Printing is best-effort and never rolls the record back.
            if let (Some(record_id), Some(table_id)) = (
                v.get("id").and_then(|x| x.as_str()).map(str::to_string),
                v.get("table_id").and_then(|x| x.as_str()).map(str::to_string),
            ) {
                if let Some(print) = crate::printing::jobs::after_submit(&repo, &layout_id, &record_id, &table_id, &client_id).await {
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("print".into(), print);
                    }
                }
            }
            (StatusCode::OK, Json(v)).into_response()
        }
        Ok(SubmitOutcome::Duplicate(v)) => (StatusCode::OK, Json(v)).into_response(),
        Err(response) => response,
    }
}

// ── Layout revision endpoints ───────────────────────────────────────────────

pub(crate) async fn revision_list_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    Ok(Json(json!({"revisions": revision_meta(&repo, &id).await?})))
}

pub(crate) async fn revision_get_handler(State(repo): State<ClientRepository>, Path((id, rev)): Path<(String, i64)>) -> Result<Json<Value>, OpError> {
    let (revision, snapshot) = revision_snapshot(&repo, &id, Some(rev)).await?.ok_or_else(|| OpError::NotFound("Revision not found".into()))?;
    Ok(Json(json!({"revision": revision, "snapshot": snapshot})))
}

#[derive(Debug, Deserialize)]
pub(crate) struct RevisionDiffQuery {
    #[serde(default)]
    against: Option<String>,
}

pub(crate) async fn revision_diff_handler(State(repo): State<ClientRepository>, Path((id, rev)): Path<(String, i64)>, Query(dq): Query<RevisionDiffQuery>) -> Result<Json<Value>, OpError> {
    let (_, snapshot) = revision_snapshot(&repo, &id, Some(rev)).await?.ok_or_else(|| OpError::NotFound("Revision not found".into()))?;
    let (label, other) = match dq.against.as_deref().unwrap_or("draft") {
        "draft" => ("draft".to_string(), serde_json::to_value(repo.get_layout(&id).await?.ok_or_else(|| OpError::NotFound("Layout not found".into()))?).unwrap_or_default()),
        n => {
            let n: i64 = n.parse().map_err(|_| OpError::Invalid("against must be 'draft' or a revision number".into()))?;
            (format!("revision {n}"), revision_snapshot(&repo, &id, Some(n)).await?.ok_or_else(|| OpError::NotFound("Revision not found".into()))?.1)
        }
    };
    Ok(Json(json!({"from": format!("revision {rev}"), "to": label, "diff": diff_layouts(&snapshot, &other)})))
}

pub(crate) async fn restore_draft_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path((id, rev)): Path<(String, i64)>) -> Result<Json<Value>, OpError> {
    let (_, snapshot) = revision_snapshot(&repo, &id, Some(rev)).await?.ok_or_else(|| OpError::NotFound("Revision not found".into()))?;
    let mut layout: crate::models::Layout = serde_json::from_value(snapshot).map_err(|e| OpError::Internal(e.to_string()))?;
    let table_id = layout.data_capture.as_ref().and_then(|c| c.get("table_id")).and_then(Value::as_str).map(str::to_string);
    layout.data_capture = None;
    layout.id = id.clone();
    layout.updated_at = now();
    crate::layout_normalize::normalize_layout(&mut layout);
    repo.save_layout(&layout).await?;
    if let Some(tid) = table_id {
        let mut binding = get_binding(&repo, &id).await?.unwrap_or_default();
        binding.table_id = Some(tid);
        set_binding(&repo, &id, &binding).await?;
    }
    sync_layout_bindings(&repo, &layout).await?;
    let _ = tx(&repo, &[audit_stmt(Some(&principal.username), "layout.restore_draft", None, Some(&id), &json!({"revision": rev}))]).await;
    Ok(Json(json!({"layout": layout, "restored_from": rev})))
}

mod directory;
pub(crate) use directory::{
    checkin_spec_from_widget,     dropdown_options, dropdown_options_from_widget, lookup_checkin, lookup_from, search_table,
    table_source_config, TableLookup,
};

fn directory_widget_props(f: &FieldSpec) -> Value {
    let mut props = json!({
        "label": f.label,
        "placeholder": "Type a name",
        "include_email": f.config.get("include_email").and_then(Value::as_bool).unwrap_or(false),
        "department": f.config.get("department").and_then(Value::as_str).unwrap_or(""),
        "org_unit": f.config.get("org_unit").and_then(Value::as_str).unwrap_or(""),
        "min_chars": f.config.get("min_chars").and_then(Value::as_u64).unwrap_or(2),
        "sources": f.config.get("sources").and_then(Value::as_str).unwrap_or("directory"),
    });
    for key in ["source_kind", "lookup_table_id", "label_key", "search_keys", "display_keys", "fill_map", "lookup_filter_key", "lookup_filter_op", "lookup_filter_value", "lookup_filter_invert"] {
        if let Some(value) = f.config.get(key) {
            props[key] = value.clone();
        }
    }
    props
}

#[cfg(test)]
mod tests;
