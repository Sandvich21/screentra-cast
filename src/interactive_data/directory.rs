//! Shared data-table features: unique keys, CSV import, hand edits, and kiosk search.
//!
//! All data tables share these capabilities. Search reads only the columns a
//! published widget asked to show, and leaves every other personal column out.

use super::{
    audit_stmt, build_field, commit_schema, is_blank, load_fields, load_table, now, q, st, st_expect, tx, tx_err, x,
    unique_hash, unique_key, valid_key, DVal, FieldInput, FieldSpec, OpError, TableRow, TxError, RECORD_COLUMNS,
};
use super::row_filter::{self, FilterOp};
use crate::api::ClientRepository;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub const KIND_SUBMISSIONS: &str = "submissions";
pub const KIND_DIRECTORY: &str = "directory";
const MAX_IMPORT_BYTES: usize = 1_500_000;
const MAX_IMPORT_ROWS: usize = 5_000;
const MAX_IMPORT_COLS: usize = 200;
const MAX_LIVE_ROWS: usize = 20_000;
const SEARCH_LIMIT: i64 = 10;

#[derive(Clone, Debug)]
pub struct TableLookup {
    /// `directory_table` (the whole list) or `signins` (rows collected today).
    pub mode: String,
    pub table_id: String,
    pub search_keys: Vec<String>,
    pub label_key: String,
    pub display_keys: Vec<String>,
    /// Form widget id → directory column key.
    pub fill_map: Map<String, Value>,
    /// Optional row filter. Empty `filter_key` means no extra filter.
    pub filter_key: String,
    pub filter_op: String,
    pub filter_value: String,
    pub filter_invert: bool,
}

impl Default for TableLookup {
    fn default() -> Self {
        Self {
            mode: "directory_table".into(),
            table_id: String::new(),
            search_keys: Vec::new(),
            label_key: String::new(),
            display_keys: Vec::new(),
            fill_map: Map::new(),
            filter_key: String::new(),
            filter_op: "equals".into(),
            filter_value: String::new(),
            filter_invert: false,
        }
    }
}

pub fn normalize_kind(kind: &str) -> Result<&'static str, String> {
    match kind.trim() {
        "" | KIND_SUBMISSIONS | KIND_DIRECTORY => Ok(KIND_DIRECTORY),
        _ => Err("Unrecognized legacy table kind".into()),
    }
}

fn is_table_source(value: &Value) -> bool {
    matches!(value.get("source_kind").and_then(Value::as_str), Some("directory_table" | "signins"))
}

fn directory_widget(widget: &Value) -> bool {
    widget.get("widget_type").or_else(|| widget.get("type")).and_then(Value::as_str) == Some("directory-person")
}

/// Props (preferred) or field config that selects a table source.
/// `None` means the box still uses the Google directory / open-entry path.
pub fn table_source_config(snapshot: &Value, field_key: Option<&str>) -> Option<Value> {
    let fields = snapshot.get("data_capture").and_then(|c| c.get("fields")).and_then(Value::as_array);
    let field = fields.and_then(|list| {
        list.iter().find(|f| {
            f.get("type").and_then(Value::as_str) == Some("directory_person")
                && field_key.map(|k| f.get("key").and_then(Value::as_str) == Some(k)).unwrap_or(true)
        })
    });
    let field_id = field.and_then(|f| f.get("id").and_then(Value::as_str));
    let dir_widgets: Vec<&Value> = snapshot
        .get("widgets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|w| directory_widget(w))
        .collect();
    let bound = field_key.and_then(|key| {
        dir_widgets.iter().copied().find(|w| {
            let bound = w.get("props").and_then(|p| p.get("data_field_id")).and_then(Value::as_str);
            bound == Some(key) || w.get("id").and_then(Value::as_str) == Some(key) || field_id.is_some_and(|id| bound == Some(id))
        })
    });
    let widget = bound.or_else(|| (dir_widgets.len() == 1).then(|| dir_widgets[0]));
    let props = widget.and_then(|w| w.get("props"));
    if props.is_some_and(is_table_source) {
        return props.cloned();
    }
    let config = field.and_then(|f| f.get("config"));
    if config.is_some_and(is_table_source) {
        return config.cloned();
    }
    None
}

fn string_list(value: &Value, key: &str, limit: usize) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| valid_key(s))
                .take(limit)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub fn lookup_from(config: &Value) -> TableLookup {
    let mode = match config.get("source_kind").and_then(Value::as_str) {
        Some("signins") => "signins",
        _ => "directory_table",
    };
    let table_id = config.get("lookup_table_id").and_then(Value::as_str).unwrap_or("").trim();
    let table_id = if table_id.len() <= 64 && table_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        table_id.to_string()
    } else {
        String::new()
    };
    let mut fill_map = Map::new();
    if let Some(obj) = config.get("fill_map").and_then(Value::as_object) {
        for (widget, column) in obj.iter().take(40) {
            let widget = widget.trim();
            let Some(column) = column.as_str().map(str::trim).filter(|s| valid_key(s)) else { continue };
            if widget.is_empty() || widget.len() > 64 || widget.chars().any(char::is_control) {
                continue;
            }
            fill_map.insert(widget.to_string(), json!(column));
        }
    }
    let filter_key = config.get("lookup_filter_key").and_then(Value::as_str).map(str::trim).filter(|s| valid_key(s)).unwrap_or("").to_string();
    let filter_op = FilterOp::parse(config.get("lookup_filter_op").and_then(Value::as_str).unwrap_or("equals"));
    let filter_value = config
        .get("lookup_filter_value")
        .and_then(Value::as_str)
        .and_then(row_filter::sanitize_filter_value)
        .unwrap_or_default();
    let filter_invert = config.get("lookup_filter_invert").and_then(Value::as_bool).unwrap_or(false);
    let filter_ready = !filter_key.is_empty() && (!filter_op.needs_value() || !filter_value.is_empty());
    TableLookup {
        mode: mode.to_string(),
        table_id,
        search_keys: string_list(config, "search_keys", 20),
        label_key: config.get("label_key").and_then(Value::as_str).map(str::trim).filter(|s| valid_key(s)).unwrap_or("").to_string(),
        display_keys: string_list(config, "display_keys", 12),
        fill_map,
        filter_key: if filter_ready { filter_key } else { String::new() },
        filter_op: filter_op.as_str().to_string(),
        filter_value: if filter_ready { filter_value } else { String::new() },
        filter_invert: filter_ready && filter_invert,
    }
}

/// Keep lookup settings when a directory field is saved. Absent keys stay absent
/// so older field configs do not grow new properties.
pub fn merge_lookup_config(obj: &Map<String, Value>, out: &mut Map<String, Value>) {
    if let Some(kind) = obj.get("source_kind").and_then(Value::as_str) {
        if matches!(kind, "directory_table" | "signins" | "google") {
            out.insert("source_kind".into(), json!(kind));
        }
    }
    if let Some(id) = obj.get("lookup_table_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        if id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            out.insert("lookup_table_id".into(), json!(id));
        }
    }
    if let Some(key) = obj.get("label_key").and_then(Value::as_str).map(str::trim).filter(|s| valid_key(s)) {
        out.insert("label_key".into(), json!(key));
    }
    for name in ["search_keys", "display_keys"] {
        let list = string_list(&Value::Object(obj.clone()), name, 20);
        if obj.contains_key(name) {
            out.insert(name.into(), json!(list));
        }
    }
    if obj.contains_key("fill_map") {
        out.insert("fill_map".into(), Value::Object(lookup_from(&Value::Object(obj.clone())).fill_map));
    }
    if let Some(key) = obj.get("lookup_filter_key").and_then(Value::as_str).map(str::trim).filter(|s| valid_key(s)) {
        out.insert("lookup_filter_key".into(), json!(key));
    }
    if obj.contains_key("lookup_filter_op") {
        out.insert("lookup_filter_op".into(), json!(FilterOp::parse(obj.get("lookup_filter_op").and_then(Value::as_str).unwrap_or("equals")).as_str()));
    }
    if let Some(value) = obj.get("lookup_filter_value").and_then(Value::as_str).and_then(row_filter::sanitize_filter_value) {
        out.insert("lookup_filter_value".into(), json!(value));
    }
    if obj.contains_key("lookup_filter_invert") {
        out.insert("lookup_filter_invert".into(), json!(obj.get("lookup_filter_invert").and_then(Value::as_bool).unwrap_or(false)));
    }
}

fn plain(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() { None } else { Some(s.to_string()) }
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "Yes" } else { "No" }.into()),
        Value::Array(items) => {
            let joined = items.iter().filter_map(plain).collect::<Vec<_>>().join("; ");
            if joined.is_empty() { None } else { Some(joined) }
        }
        Value::Object(map) => map.get("name").and_then(plain),
    }
}

fn like_pattern(query: &str) -> String {
    let mut out = String::from('%');
    for c in query.chars() {
        if c == '\\' || c == '%' || c == '_' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

fn jsonb_text(param: usize) -> String {
    format!("(CASE WHEN left(ltrim(values_json), 1) = '{{' THEN values_json::jsonb ELSE '{{}}'::jsonb END ->> ?{param})")
}

pub(crate) fn local_day_bounds() -> (String, String) {
    let local = chrono::Local::now();
    let start = local.date_naive().and_hms_opt(0, 0, 0).and_then(|t| t.and_local_timezone(local.timezone()).earliest()).unwrap_or(local);
    let end_day = local.date_naive().succ_opt().unwrap_or(local.date_naive());
    let end = end_day.and_hms_opt(0, 0, 0).and_then(|t| t.and_local_timezone(local.timezone()).earliest()).unwrap_or(start);
    (start.with_timezone(&chrono::Utc).to_rfc3339(), end.with_timezone(&chrono::Utc).to_rfc3339())
}

/// Case-insensitive contains match on the columns the layout chose.
/// Personal columns are returned only when they are the label or a suggestion column.
pub async fn search_table(repo: &ClientRepository, lookup: &TableLookup, query: &str, limit: i64) -> Result<Vec<Value>, String> {
    if lookup.table_id.is_empty() || lookup.label_key.is_empty() {
        return Ok(Vec::new());
    }
    let Some(table) = load_table(repo, &lookup.table_id).await? else {
        return Ok(Vec::new());
    };
    if table.archived_at.is_some() {
        return Ok(Vec::new());
    }
    let fields = load_fields(repo, &table.id).await?;
    let visible = |key: &str| fields.iter().any(|f| f.visible() && f.key == key);
    if !visible(&lookup.label_key) {
        return Ok(Vec::new());
    }
    let mut search_keys: Vec<String> = lookup.search_keys.iter().filter(|k| visible(k)).cloned().collect();
    if search_keys.is_empty() {
        search_keys.push(lookup.label_key.clone());
    }
    let display_keys: Vec<String> = lookup.display_keys.iter().filter(|k| visible(k) && k.as_str() != lookup.label_key).cloned().collect();
    let limit = limit.clamp(1, SEARCH_LIMIT);
    let signins = lookup.mode == "signins";
    let (day_start, day_end) = local_day_bounds();
    let mut params = vec![DVal::t(&table.id)];
    let mut sql = String::from("SELECT id, values_json FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL");
    if signins {
        params.push(DVal::t(&day_start));
        params.push(DVal::t(&day_end));
        sql.push_str(" AND collected_at >= ?2 AND collected_at < ?3");
    }
    let pattern_idx = params.len() + 1;
    params.push(DVal::t(like_pattern(query)));
    sql.push_str(" AND (");
    for (i, key) in search_keys.iter().enumerate() {
        if i > 0 {
            sql.push_str(" OR ");
        }
        params.push(DVal::t(key));
        sql.push_str(&jsonb_text(params.len()));
        sql.push_str(&format!(" ILIKE ?{pattern_idx} ESCAPE '\\'"));
    }
    sql.push(')');
    if !lookup.filter_key.is_empty() {
        if !visible(&lookup.filter_key) {
            return Ok(Vec::new());
        }
        let op = FilterOp::parse(&lookup.filter_op);
        if op.needs_value() && lookup.filter_value.is_empty() {
            return Ok(Vec::new());
        }
        params.push(DVal::t(&lookup.filter_key));
        let key_idx = params.len();
        params.push(DVal::t(&lookup.filter_value));
        let value_idx = params.len();
        params.push(DVal::t(op.as_str()));
        let op_idx = params.len();
        params.push(DVal::t(row_filter::invert_flag(lookup.filter_invert)));
        let invert_idx = params.len();
        sql.push_str(" AND ");
        sql.push_str(&row_filter::sql_predicate(row_filter::values_json_doc(), key_idx, value_idx, op_idx, invert_idx));
    }
    if signins {
        sql.push_str(" ORDER BY collected_at DESC, id DESC");
    } else {
        params.push(DVal::t(&lookup.label_key));
        sql.push_str(&format!(" ORDER BY lower(coalesce({}, '')) , id", jsonb_text(params.len())));
    }
    params.push(DVal::i(limit));
    sql.push_str(&format!(" LIMIT ?{}", params.len()));
    let rows = q(repo, &sql, &params).await?;
    let mut matches = Vec::new();
    for row in rows {
        let Some(values) = row[1].text().and_then(|s| serde_json::from_str::<Map<String, Value>>(&s).ok()) else { continue };
        let Some(name) = values.get(&lookup.label_key).and_then(plain) else { continue };
        let mut columns = Map::new();
        for key in &display_keys {
            if let Some(text) = values.get(key).and_then(plain) {
                columns.insert(key.clone(), json!(text));
            }
        }
        let mut fills = Map::new();
        for (widget, column) in &lookup.fill_map {
            let Some(column) = column.as_str() else { continue };
            if !visible(column) {
                continue;
            }
            let pii = fields.iter().any(|f| f.key == column && f.pii);
            let displayed = column == lookup.label_key || display_keys.iter().any(|k| k == column);
            if pii && !displayed {
                continue;
            }
            if let Some(text) = values.get(column).and_then(plain) {
                fills.insert(widget.clone(), json!(text));
            }
        }
        matches.push(json!({
            "name": name,
            "source": if signins { "signins" } else { "table" },
            "record_id": row[0].s(),
            "columns": columns,
            "fills": fills,
        }));
    }
    Ok(matches)
}

// ── CSV ──────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize)]
pub struct ImportColumn {
    pub header: String,
    #[serde(default)]
    pub index: Option<usize>,
    #[serde(default)]
    pub field: Option<String>,
    #[serde(default)]
    pub create: bool,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default, rename = "type")]
    pub field_type: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ImportPayload {
    pub csv: String,
    #[serde(default)]
    pub mode: String,
    pub key: String,
    #[serde(default)]
    pub mapping: Vec<ImportColumn>,
}

#[derive(Clone, Debug)]
struct PlannedRow {
    row: usize,
    record_id: Option<String>,
    key_display: String,
    values: Map<String, Value>,
}

struct ImportPlan {
    mode: &'static str,
    key: String,
    adds: Vec<PlannedRow>,
    updates: Vec<PlannedRow>,
    unchanged: Vec<(usize, String)>,
    skips: Vec<(usize, String)>,
    errors: Vec<(usize, String)>,
    new_fields: Vec<FieldSpec>,
    schema_fields: Vec<FieldSpec>,
    removed: usize,
}

struct LiveRow {
    id: String,
    values: Map<String, Value>,
}

pub fn parse_csv(input: &str) -> Result<(Vec<String>, Vec<Vec<String>>), String> {
    let input = input.trim_start_matches('\u{feff}');
    if input.len() > MAX_IMPORT_BYTES {
        return Err("CSV file must be at most 1.5 MB".into());
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if quoted {
            if c == '"' {
                if chars.get(i + 1) == Some(&'"') {
                    cell.push('"');
                    i += 2;
                    continue;
                }
                quoted = false;
                i += 1;
                continue;
            }
            cell.push(c);
            i += 1;
            continue;
        }
        match c {
            '"' if cell.is_empty() => {
                quoted = true;
                i += 1;
            }
            ',' => {
                row.push(std::mem::take(&mut cell));
                i += 1;
            }
            '\n' | '\r' => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
                if c == '\r' && chars.get(i + 1) == Some(&'\n') {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            _ => {
                cell.push(c);
                i += 1;
            }
        }
    }
    if quoted {
        return Err("The CSV has an unclosed quote".into());
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    if rows.last().is_some_and(|r| r.iter().all(|c| c.trim().is_empty())) {
        rows.pop();
    }
    if rows.is_empty() {
        return Err("The CSV file is empty".into());
    }
    let header: Vec<String> = rows.remove(0).into_iter().map(|h| h.trim().to_string()).collect();
    if header.is_empty() || header.iter().all(|h| h.is_empty()) {
        return Err("The CSV file has no column names".into());
    }
    if header.len() > MAX_IMPORT_COLS {
        return Err(format!("At most {MAX_IMPORT_COLS} columns"));
    }
    if rows.len() > MAX_IMPORT_ROWS {
        return Err(format!("Import at most {MAX_IMPORT_ROWS} rows at a time"));
    }
    let width = header.len();
    let rows = rows
        .into_iter()
        .map(|mut r| {
            if r.len() < width {
                r.resize(width, String::new());
            } else {
                r.truncate(width);
            }
            r
        })
        .collect();
    Ok((header, rows))
}

fn import_mode(mode: &str) -> Result<&'static str, OpError> {
    match mode.trim() {
        "upsert" | "append" | "update" => Ok("upsert"),
        "replace" => Ok("replace"),
        _ => Err(OpError::Invalid("Choose Append / update or Replace all".into())),
    }
}

fn resolve_columns(header: &[String], mapping: &[ImportColumn], fields: &[FieldSpec], version: i64) -> Result<(Vec<(usize, String)>, Vec<FieldSpec>, Vec<FieldSpec>), OpError> {
    if mapping.is_empty() {
        return Err(OpError::Invalid("Map at least the key column".into()));
    }
    let mut used_cols: HashSet<usize> = HashSet::new();
    let mut used_fields: HashSet<String> = HashSet::new();
    let mut created: Vec<FieldSpec> = Vec::new();
    let mut bound: Vec<(usize, String)> = Vec::new();
    let mut taken: Vec<String> = fields.iter().map(|f| f.key.clone()).collect();
    for col in mapping {
        let index = if let Some(index) = col.index {
            if index >= header.len() {
                return Err(OpError::Invalid(format!("Column {} is not in the file", index + 1)));
            }
            index
        } else {
            let name = col.header.trim();
            header.iter().position(|h| h == name).ok_or_else(|| OpError::Invalid(format!("The file has no column named \"{name}\"")))?
        };
        if !used_cols.insert(index) {
            return Err(OpError::Invalid(format!("\"{}\" is mapped more than once", header[index])));
        }
        let key = if let Some(existing) = col.field.as_deref().map(str::trim).filter(|k| valid_key(k)) {
            let known = fields.iter().any(|f| f.key == existing) || created.iter().any(|f| f.key == existing);
            if known || col.create {
                existing.to_string()
            } else {
                return Err(OpError::Invalid(format!("This table has no field \"{existing}\"")));
            }
        } else if col.create {
            unique_key(&super::sanitize_key(if col.header.trim().is_empty() { &header[index] } else { col.header.trim() }), &taken)
        } else {
            return Err(OpError::Invalid(format!("Choose a field for \"{}\" or create one", header[index])));
        };
        if !used_fields.insert(key.clone()) {
            return Err(OpError::Invalid(format!("Two columns are mapped to \"{key}\"")));
        }
        if fields.iter().any(|f| f.key == key) {
            bound.push((index, key));
            continue;
        }
        let label = col.label.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(header[index].as_str()).to_string();
        let field_type = col.field_type.clone().unwrap_or_else(|| "text".into());
        let pii = matches!(field_type.as_str(), "email" | "phone");
        let input = FieldInput {
            label: Some(label),
            field_type: Some(field_type),
            key: Some(key.clone()),
            pii: Some(pii),
            ..Default::default()
        };
        let position = fields.iter().chain(created.iter()).map(|f| f.position).max().unwrap_or(-1) + 1;
        let spec = build_field(&input, &taken, version, position).map_err(OpError::Invalid)?;
        taken.push(spec.key.clone());
        bound.push((index, spec.key.clone()));
        created.push(spec);
    }
    let mut schema = fields.to_vec();
    schema.extend(created.iter().cloned());
    Ok((bound, created, schema))
}

fn infer_created_types(header: &[String], rows: &[Vec<String>], mapping: &[ImportColumn], fields: &[FieldSpec], version: i64) -> Result<(Vec<(usize, String)>, Vec<FieldSpec>, Vec<FieldSpec>), OpError> {
    let mut mapping = mapping.to_vec();
    for col in mapping.iter_mut() {
        if !col.create || col.field_type.as_deref().is_some_and(|t| !t.is_empty()) {
            continue;
        }
        if col.field.as_deref().is_some_and(|key| fields.iter().any(|f| f.key == key)) {
            continue;
        }
        let index = col.index.or_else(|| header.iter().position(|h| h == col.header.trim()));
        let Some(index) = index else { continue };
        let samples: Vec<Value> = rows.iter().filter_map(|r| r.get(index)).map(|c| c.trim()).filter(|c| !c.is_empty()).take(200).map(|c| json!(c)).collect();
        let (ty, _) = super::infer_type(&samples);
        let ty = if matches!(ty.as_str(), "select" | "multiselect" | "directory_person") { "text".into() } else { ty };
        col.field_type = Some(ty);
    }
    resolve_columns(header, &mapping, fields, version)
}

fn plan_rows(header_width: usize, rows: &[Vec<String>], bound: &[(usize, String)], fields: &[FieldSpec], key: &str, mode: &str, existing: &[LiveRow]) -> Result<ImportPlan, OpError> {
    if !fields.iter().any(|f| f.visible() && f.key == key) {
        return Err(OpError::Invalid("The key column is not on this table".into()));
    }
    if !bound.iter().any(|(_, k)| k == key) {
        return Err(OpError::Invalid("Map a CSV column to the key column".into()));
    }
    let mut by_key: HashMap<String, String> = HashMap::new();
    for row in existing {
        if let Some(token) = row.values.get(key).filter(|v| !is_blank(v)).map(unique_hash) {
            if by_key.insert(token, row.id.clone()).is_some() && mode != "replace" {
                return Err(OpError::Conflict("The key column already has duplicate values. Clean those rows, or use Replace all.".into()));
            }
        }
    }
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut seen_unique: HashMap<String, HashSet<String>> = HashMap::new();
    let mut adds = Vec::new();
    let mut updates = Vec::new();
    let mut unchanged = Vec::new();
    let mut skips = Vec::new();
    let mut errors = Vec::new();
    for (offset, cells) in rows.iter().enumerate() {
        let row_no = offset + 2;
        let padded = if cells.len() < header_width {
            let mut c = cells.clone();
            c.resize(header_width, String::new());
            c
        } else {
            cells.clone()
        };
        if padded.iter().all(|c| c.trim().is_empty()) {
            skips.push((row_no, "Empty row".into()));
            continue;
        }
        let mut raw = Map::new();
        for (index, field_key) in bound {
            let text = padded.get(*index).map(|s| s.trim()).unwrap_or("");
            if text.is_empty() {
                raw.insert(field_key.clone(), Value::Null);
            } else {
                raw.insert(field_key.clone(), json!(text));
            }
        }
        let key_raw = raw.get(key).cloned().unwrap_or(Value::Null);
        if is_blank(&key_raw) {
            skips.push((row_no, "Missing key".into()));
            continue;
        }
        match super::validate_record(fields, &raw) {
            Err(list) => {
                let message = list.iter().map(|e| format!("{}: {}", e.label, e.message)).collect::<Vec<_>>().join("; ");
                errors.push((row_no, message));
                continue;
            }
            Ok((clean, _)) => {
                let token = unique_hash(clean.get(key).unwrap_or(&Value::Null));
                if !seen_keys.insert(token.clone()) {
                    errors.push((row_no, "This key is repeated earlier in the file".into()));
                    continue;
                }
                let mut unique_error = None;
                for field in fields.iter().filter(|f| f.visible() && f.unique && f.key != key) {
                    let Some(value) = clean.get(&field.key) else { continue };
                    let hash = unique_hash(value);
                    let file_seen = seen_unique.entry(field.key.clone()).or_default();
                    if !file_seen.insert(hash.clone()) {
                        unique_error = Some(format!("{} is repeated earlier in the file", field.label));
                        break;
                    }
                    if mode == "upsert" {
                        let owner = existing.iter().find(|row| row.values.get(&field.key).is_some_and(|v| !is_blank(v) && unique_hash(v) == hash));
                        let updating = by_key.get(&token);
                        if owner.is_some_and(|row| updating.map(|id| id != &row.id).unwrap_or(true)) {
                            unique_error = Some(format!("Another row already has this {}", field.label));
                            break;
                        }
                    }
                }
                if let Some(message) = unique_error {
                    errors.push((row_no, message));
                    continue;
                }
                let key_display = plain(clean.get(key).unwrap_or(&Value::Null)).unwrap_or_default();
                if mode == "replace" {
                    adds.push(PlannedRow { row: row_no, record_id: None, key_display, values: clean });
                } else if let Some(id) = by_key.get(&token) {
                    let same = existing.iter().find(|row| row.id == *id).is_some_and(|row| values_same(&row.values, &clean, fields));
                    if same {
                        unchanged.push((row_no, key_display));
                    } else {
                        updates.push(PlannedRow { row: row_no, record_id: Some(id.clone()), key_display, values: clean });
                    }
                } else {
                    adds.push(PlannedRow { row: row_no, record_id: None, key_display, values: clean });
                }
            }
        }
    }
    Ok(ImportPlan {
        mode: if mode == "replace" { "replace" } else { "upsert" },
        key: key.to_string(),
        adds,
        updates,
        unchanged,
        skips,
        errors,
        new_fields: Vec::new(),
        schema_fields: fields.to_vec(),
        removed: if mode == "replace" { existing.len() } else { 0 },
    })
}

fn sample_rows(rows: &[PlannedRow], fields: &[FieldSpec], mask: bool) -> Vec<Value> {
    rows.iter().take(8).map(|row| {
        let mut values = row.values.clone();
        if mask {
            for field in fields.iter().filter(|f| f.pii) {
                if values.contains_key(&field.key) {
                    values.insert(field.key.clone(), json!("•••"));
                }
            }
        }
        json!({"row": row.row, "key": row.key_display, "values": values})
    }).collect()
}

fn plan_json(plan: &ImportPlan, fields: &[FieldSpec], mask: bool, committed: bool) -> Value {
    json!({
        "mode": plan.mode,
        "key": plan.key,
        "adds": plan.adds.len(),
        "updates": plan.updates.len(),
        "unchanged": plan.unchanged.len(),
        "skips": plan.skips.len(),
        "errors": plan.errors.len(),
        "removed": plan.removed,
        "committed": committed,
        "new_fields": plan.new_fields.iter().map(|f| json!({"key": f.key, "label": f.label, "type": f.field_type, "pii": f.pii})).collect::<Vec<_>>(),
        "samples": {
            "adds": sample_rows(&plan.adds, fields, mask),
            "updates": sample_rows(&plan.updates, fields, mask),
        },
        "skip_rows": plan.skips.iter().take(20).map(|(row, message)| json!({"row": row, "message": message})).collect::<Vec<_>>(),
        "error_rows": plan.errors.iter().take(20).map(|(row, message)| json!({"row": row, "message": message})).collect::<Vec<_>>(),
    })
}

async fn live_rows(repo: &ClientRepository, table_id: &str) -> Result<Vec<LiveRow>, OpError> {
    let rows = q(repo, "SELECT id, values_json FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL ORDER BY received_at, id LIMIT ?2", &[DVal::t(table_id), DVal::i((MAX_LIVE_ROWS + 1) as i64)]).await?;
    if rows.len() > MAX_LIVE_ROWS {
        return Err(OpError::Invalid(format!("This table has more than {MAX_LIVE_ROWS} rows. Split the import.")));
    }
    Ok(rows
        .iter()
        .map(|r| LiveRow { id: r[0].s(), values: r[1].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default() })
        .collect())
}

async fn prepare(repo: &ClientRepository, table_id: &str, payload: &ImportPayload) -> Result<(TableRow, Vec<FieldSpec>, Vec<LiveRow>, ImportPlan), OpError> {
    let table = load_table(repo, table_id).await?.ok_or_else(|| OpError::NotFound("Table not found".into()))?;
    if table.archived_at.is_some() {
        return Err(OpError::Conflict("Restore this table before importing".into()));
    }
    let mode = import_mode(&payload.mode)?;
    let key = payload.key.trim();
    if !valid_key(key) {
        return Err(OpError::Invalid("Choose a key column".into()));
    }
    if table.key_field_id.as_deref().is_some_and(|id| !id.is_empty()) {
        let fields = load_fields(repo, table_id).await?;
        let locked = fields.iter().find(|f| f.id == table.key_field_id.as_deref().unwrap_or(""));
        if locked.is_some_and(|f| f.key != key) {
            return Err(OpError::Invalid(format!("This table's key column is \"{}\"", locked.map(|f| f.label.as_str()).unwrap_or("the chosen field"))));
        }
    }
    let (header, csv_rows) = parse_csv(&payload.csv).map_err(OpError::Invalid)?;
    let old = load_fields(repo, table_id).await?;
    let version = table.schema_version + 1;
    let (bound, new_fields, mut schema) = infer_created_types(&header, &csv_rows, &payload.mapping, &old, version)?;
    let key_field = schema.iter_mut().find(|f| f.key == key).ok_or_else(|| OpError::Invalid("The key column is not on this table. Map a column onto it, or create it from the file.".into()))?;
    if key_field.hidden_in_version.is_some() {
        return Err(OpError::Invalid("The key column is hidden. Restore it before importing.".into()));
    }
    key_field.unique = true;
    let existing = live_rows(repo, table_id).await?;
    let mut plan = plan_rows(header.len(), &csv_rows, &bound, &schema, key, mode, &existing)?;
    plan.new_fields = new_fields;
    plan.schema_fields = schema;
    Ok((table, old, existing, plan))
}

async fn apply_schema(repo: &ClientRepository, table: &TableRow, old: &[FieldSpec], plan: &ImportPlan, existing: &[LiveRow], actor: Option<&str>) -> Result<i64, OpError> {
    let key_field = plan.schema_fields.iter().find(|f| f.key == plan.key).ok_or_else(|| OpError::Internal("key field missing".into()))?;
    let key_id = key_field.id.clone();
    let was_unique = old.iter().any(|f| f.id == key_id && f.unique);
    let changed = !super::diff_fields(old, &plan.schema_fields).is_empty();
    let mut extra = Vec::new();
    if table.key_field_id.as_deref() != Some(key_id.as_str()) {
        extra.push(st(
            "UPDATE data_tables SET key_field_id = ?1 WHERE id = ?2",
            vec![DVal::t(&key_id), DVal::t(&table.id)],
        ));
    }
    let version = if changed || !extra.is_empty() {
        // Unique-key backfill for rows this import does not rewrite. Replace deletes every key first.
        if changed && !was_unique && plan.mode == "upsert" {
            let touched: HashSet<&str> = plan.updates.iter().filter_map(|r| r.record_id.as_deref()).collect();
            for row in existing {
                if touched.contains(row.id.as_str()) {
                    continue;
                }
                if let Some(value) = row.values.get(&plan.key).filter(|v| !is_blank(v)) {
                    extra.push(st(
                        "INSERT INTO data_unique_keys (table_id, field_id, value_hash, record_id) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (table_id, field_id, value_hash) DO NOTHING",
                        vec![DVal::t(&table.id), DVal::t(&key_id), DVal::t(unique_hash(value)), DVal::t(&row.id)],
                    ));
                }
            }
        }
        commit_schema(repo, table, old, plan.schema_fields.clone(), "directory.schema", actor, extra).await?
    } else {
        table.schema_version
    };
    Ok(version)
}

fn unique_inserts(table_id: &str, record_id: &str, fields: &[FieldSpec], values: &Map<String, Value>) -> Vec<super::DStmt> {
    let mut out = Vec::new();
    for field in fields.iter().filter(|f| f.unique && f.visible()) {
        if let Some(value) = values.get(&field.key).filter(|v| !is_blank(v)) {
            out.push(st_expect(
                "INSERT INTO data_unique_keys (table_id, field_id, value_hash, record_id) VALUES (?1, ?2, ?3, ?4)",
                vec![DVal::t(table_id), DVal::t(&field.id), DVal::t(unique_hash(value)), DVal::t(record_id)],
            ));
        }
    }
    out
}

fn record_insert(table_id: &str, record_id: &str, version: i64, values: &Map<String, Value>, source: &str, at: &str) -> super::DStmt {
    st_expect(
        &format!("INSERT INTO data_records ({RECORD_COLUMNS}) VALUES (?1, ?2, ?3, NULL, NULL, ?4, NULL, NULL, NULL, NULL, NULL, ?5, ?5, ?6, 1, NULL, NULL)"),
        vec![DVal::t(record_id), DVal::t(table_id), DVal::i(version), DVal::t(Value::Object(values.clone()).to_string()), DVal::t(at), DVal::t(source)],
    )
}

async fn write_plan(repo: &ClientRepository, table: &TableRow, version: i64, fields: &[FieldSpec], plan: &ImportPlan, actor: Option<&str>) -> Result<(), OpError> {
    let at = now();
    let mut statements = Vec::new();
    if plan.mode == "replace" {
        statements.push(st(
            "UPDATE data_records SET deleted_at = ?1 WHERE table_id = ?2 AND deleted_at IS NULL",
            vec![DVal::t(&at), DVal::t(&table.id)],
        ));
        statements.push(st("DELETE FROM data_unique_keys WHERE table_id = ?1", vec![DVal::t(&table.id)]));
    }
    for row in plan.updates.iter().chain(plan.adds.iter()) {
        let id = row.record_id.clone().unwrap_or_else(|| Uuid::new_v4().to_string());
        if row.record_id.is_some() {
            statements.push(st_expect(
                "UPDATE data_records SET values_json = ?1, schema_version = ?2, received_at = ?3, source = 'import' WHERE id = ?4 AND table_id = ?5 AND deleted_at IS NULL",
                vec![DVal::t(Value::Object(row.values.clone()).to_string()), DVal::i(version), DVal::t(&at), DVal::t(&id), DVal::t(&table.id)],
            ));
            statements.push(st("DELETE FROM data_unique_keys WHERE record_id = ?1", vec![DVal::t(&id)]));
        } else {
            statements.push(record_insert(&table.id, &id, version, &row.values, "import", &at));
        }
        statements.extend(unique_inserts(&table.id, &id, fields, &row.values));
    }
    statements.push(audit_stmt(
        actor,
        "records.import",
        Some(&table.id),
        Some(&table.name),
        &json!({"mode": plan.mode, "adds": plan.adds.len(), "updates": plan.updates.len(), "unchanged": plan.unchanged.len(), "skips": plan.skips.len(), "errors": plan.errors.len(), "removed": plan.removed, "key": plan.key}),
    ));
    tx(repo, &statements).await.map_err(|e| match e {
        TxError::Other(m) if m.contains("duplicate key") || m.contains("unique") => {
            OpError::Conflict("A row with that key was saved while importing. Preview the file again.".into())
        }
        other => tx_err(other, "Import"),
    })?;
    Ok(())
}

pub async fn preview_import(repo: &ClientRepository, table_id: &str, payload: &ImportPayload, mask: bool) -> Result<Value, OpError> {
    let (_, _, _, plan) = prepare(repo, table_id, payload).await?;
    Ok(plan_json(&plan, &plan.schema_fields, mask, false))
}

fn values_same(existing: &Map<String, Value>, clean: &Map<String, Value>, fields: &[FieldSpec]) -> bool {
    fields.iter().filter(|f| f.visible()).all(|f| {
        let left = existing.get(&f.key).filter(|v| !is_blank(v));
        let right = clean.get(&f.key).filter(|v| !is_blank(v));
        left == right
    })
}

fn import_changes_schema(table: &TableRow, old: &[FieldSpec], plan: &ImportPlan) -> bool {
    if !super::diff_fields(old, &plan.schema_fields).is_empty() {
        return true;
    }
    let key_id = plan.schema_fields.iter().find(|f| f.key == plan.key).map(|f| f.id.as_str());
    table.key_field_id.as_deref() != key_id
}

pub async fn commit_import(repo: &ClientRepository, table_id: &str, payload: &ImportPayload, actor: Option<&str>) -> Result<Value, OpError> {
    let (table, old, existing, plan) = prepare(repo, table_id, payload).await?;
    let structural = import_changes_schema(&table, &old, &plan);
    let writes_rows = !plan.adds.is_empty() || !plan.updates.is_empty() || (plan.mode == "replace" && plan.removed > 0 && !plan.adds.is_empty());
    if !writes_rows && !structural {
        if plan.unchanged.is_empty() {
            return Err(OpError::Invalid(format!(
                "Nothing to import. {} row(s) have errors and {} were skipped.",
                plan.errors.len(),
                plan.skips.len()
            )));
        }
        // Identical rows are not rewritten and do not land in history.
        return Ok(plan_json(&plan, &plan.schema_fields, false, true));
    }
    let version = apply_schema(repo, &table, &old, &plan, &existing, actor).await?;
    if writes_rows || plan.mode == "replace" {
        write_plan(repo, &table, version, &plan.schema_fields, &plan, actor).await?;
    }
    crate::show_on_trigger::notify_table_changed(repo, table_id).await;
    Ok(plan_json(&plan, &plan.schema_fields, false, true))
}

pub async fn set_directory_key(repo: &ClientRepository, table: &TableRow, key: &str, actor: Option<&str>) -> Result<TableRow, OpError> {
    let key = key.trim();
    if key.is_empty() {
        return Err(OpError::Invalid("Choose a key column".into()));
    }
    let old = load_fields(repo, &table.id).await?;
    let mut schema = old.clone();
    let field = schema.iter_mut().find(|f| f.id == key || f.key == key).ok_or_else(|| OpError::NotFound("Field not found".into()))?;
    if field.hidden_in_version.is_some() {
        return Err(OpError::Invalid("Restore the field before using it as the key".into()));
    }
    let key_name = field.key.clone();
    let key_id = field.id.clone();
    field.unique = true;
    let existing = live_rows(repo, &table.id).await?;
    let mut seen = HashSet::new();
    for row in &existing {
        if let Some(value) = row.values.get(&key_name).filter(|v| !is_blank(v)) {
            if !seen.insert(unique_hash(value)) {
                return Err(OpError::Conflict("That column already has duplicate values".into()));
            }
        }
    }
    let was_unique = old.iter().any(|f| f.id == key_id && f.unique);
    let mut extra = vec![st("UPDATE data_tables SET key_field_id = ?1 WHERE id = ?2", vec![DVal::t(&key_id), DVal::t(&table.id)])];
    if !was_unique {
        for row in &existing {
            if let Some(value) = row.values.get(&key_name).filter(|v| !is_blank(v)) {
                extra.push(st(
                    "INSERT INTO data_unique_keys (table_id, field_id, value_hash, record_id) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (table_id, field_id, value_hash) DO NOTHING",
                    vec![DVal::t(&table.id), DVal::t(&key_id), DVal::t(unique_hash(value)), DVal::t(&row.id)],
                ));
            }
        }
    }
    if super::diff_fields(&old, &schema).is_empty() && table.key_field_id.as_deref() == Some(key_id.as_str()) {
        return load_table(repo, &table.id).await?.ok_or_else(|| OpError::Internal("table vanished".into()));
    }
    if super::diff_fields(&old, &schema).is_empty() {
        extra.push(audit_stmt(actor, "directory.key", Some(&table.id), Some(&key_name), &json!({"field_id": key_id})));
        extra.insert(0, st("UPDATE data_tables SET updated_at = ?1 WHERE id = ?2", vec![DVal::t(now()), DVal::t(&table.id)]));
        tx(repo, &extra).await.map_err(|e| tx_err(e, "Key column"))?;
    } else {
        commit_schema(repo, table, &old, schema, "directory.key", actor, extra).await?;
    }
    load_table(repo, &table.id).await?.ok_or_else(|| OpError::Internal("table vanished".into()))
}

fn editable_table(table: &TableRow) -> Result<&TableRow, OpError> {
    if table.archived_at.is_some() {
        return Err(OpError::Conflict("Restore this table before changing its rows".into()));
    }
    Ok(table)
}

/// `preserve_pii` keeps stored personal values, so a masked role cannot overwrite them with blanks or bullets.
pub async fn save_directory_record(
    repo: &ClientRepository,
    table_id: &str,
    record_id: Option<&str>,
    mut values: Map<String, Value>,
    preserve_pii: bool,
    actor: Option<&str>,
) -> Result<Value, OpError> {
    let table = load_table(repo, table_id).await?.ok_or_else(|| OpError::NotFound("Table not found".into()))?;
    editable_table(&table)?;
    let fields = load_fields(repo, table_id).await?;
    let existing = if let Some(id) = record_id {
        if !super::valid_record_id(id) {
            return Err(OpError::NotFound("Record not found".into()));
        }
        let rows = q(repo, &format!("SELECT {RECORD_COLUMNS} FROM data_records WHERE id = ?1 AND table_id = ?2 AND deleted_at IS NULL"), &[DVal::t(id), DVal::t(table_id)]).await?;
        let row = rows.into_iter().next().ok_or_else(|| OpError::NotFound("Record not found".into()))?;
        Some((id.to_string(), row))
    } else {
        None
    };
    if preserve_pii {
        if let Some((_, ref row)) = existing {
            let stored: Map<String, Value> = row[5].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            for field in fields.iter().filter(|f| f.pii && f.visible()) {
                match stored.get(&field.key) {
                    Some(value) => { values.insert(field.key.clone(), value.clone()); }
                    None => { values.remove(&field.key); }
                }
            }
        }
    }
    if let Some(key_id) = table.key_field_id.as_deref() {
        if let Some(field) = fields.iter().find(|f| f.id == key_id) {
            let raw = values.get(&field.key).cloned().unwrap_or(Value::Null);
            if is_blank(&raw) {
                return Err(OpError::Invalid(format!("{} is the key column and cannot be empty", field.label)));
            }
        }
    }
    let (clean, _) = super::validate_record(&fields, &values).map_err(|errors| {
        OpError::Invalid(errors.iter().map(|e| format!("{}: {}", e.label, e.message)).collect::<Vec<_>>().join("; "))
    })?;
    for field in fields.iter().filter(|f| f.visible() && f.unique) {
        let Some(value) = clean.get(&field.key) else { continue };
        let hash = unique_hash(value);
        let rows = q(
            repo,
            "SELECT record_id FROM data_unique_keys WHERE table_id = ?1 AND field_id = ?2 AND value_hash = ?3",
            &[DVal::t(table_id), DVal::t(&field.id), DVal::t(&hash)],
        )
        .await?;
        if let Some(owner) = rows.first() {
            let same = existing.as_ref().is_some_and(|(id, _)| id == &owner[0].s());
            if !same {
                return Err(OpError::Conflict(format!("Another row already has this {}", field.label)));
            }
        }
    }
    let at = now();
    let id = existing.as_ref().map(|(id, _)| id.clone()).unwrap_or_else(|| Uuid::new_v4().to_string());
    let mut statements = Vec::new();
    if existing.is_some() {
        statements.push(st_expect(
            "UPDATE data_records SET values_json = ?1, schema_version = ?2, received_at = ?3, source = 'admin' WHERE id = ?4 AND table_id = ?5 AND deleted_at IS NULL",
            vec![DVal::t(Value::Object(clean.clone()).to_string()), DVal::i(table.schema_version), DVal::t(&at), DVal::t(&id), DVal::t(table_id)],
        ));
        statements.push(st("DELETE FROM data_unique_keys WHERE record_id = ?1", vec![DVal::t(&id)]));
    } else {
        statements.push(record_insert(table_id, &id, table.schema_version, &clean, "admin", &at));
    }
    statements.extend(unique_inserts(table_id, &id, &fields, &clean));
    let action = if existing.is_some() { "records.update" } else { "records.create" };
    let changed: Vec<&str> = clean.keys().map(String::as_str).collect();
    statements.push(audit_stmt(actor, action, Some(table_id), Some(&id), &json!({"fields": changed})));
    tx(repo, &statements).await.map_err(|e| match e {
        TxError::Other(m) if m.contains("duplicate key") || m.contains("unique") => OpError::Conflict("Another row already uses that value".into()),
        other => tx_err(other, "Record"),
    })?;
    if table.report_include_admin {
        if let Some((_, ref row)) = existing {
            let before: Map<String, Value> = row[5].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            let touched: Vec<String> = fields.iter().filter(|f| f.visible()).map(|f| f.key.clone()).collect();
            super::reporting::capture_update_best_effort(
                repo, &table, &fields, &id, None, "admin", &before, &clean, Some(&touched),
            ).await;
        } else {
            super::reporting::capture_insert_best_effort(repo, &table, &fields, &id, None, "admin", &clean).await;
        }
    }
    let rows = q(repo, &format!("SELECT {RECORD_COLUMNS} FROM data_records WHERE id = ?1"), &[DVal::t(&id)]).await?;
    let record = rows.into_iter().next().ok_or_else(|| OpError::Internal("record vanished".into()))?;
    crate::show_on_trigger::notify_table_changed(repo, table_id).await;
    Ok(super::record_from_row(&record))
}

/// Request deletion: archive immediately, retain all rows for 30 days, then let
/// the maintenance worker remove the table and its dependent data.
pub async fn request_table_deletion(repo: &ClientRepository, id: &str, actor: Option<&str>, role: &str) -> Result<String, OpError> {
    if role != "admin" {
        return Err(OpError::Forbidden("Only an administrator can delete a table".into()));
    }
    let table = load_table(repo, id).await?.ok_or_else(|| OpError::NotFound("Table not found".into()))?;
    let requested = table.deletion_requested_at.unwrap_or_else(now);
    let archived = table.archived_at.unwrap_or_else(now);
    tx(repo, &[
        st("UPDATE data_tables SET archived_at = ?1, deletion_requested_at = ?2, updated_at = ?3 WHERE id = ?4", vec![DVal::t(&archived), DVal::t(&requested), DVal::t(now()), DVal::t(id)]),
        audit_stmt(actor, "table.delete_requested", Some(id), Some(&table.name), &json!({"grace_days": TABLE_DELETE_GRACE_DAYS, "requested_at": requested})),
    ]).await.map_err(|e| tx_err(e, "Table"))?;
    Ok(requested)
}

pub(crate) const TABLE_DELETE_GRACE_DAYS: i64 = 30;

fn table_deletion_is_due(requested_at: &str, now: chrono::DateTime<chrono::Utc>) -> bool {
    chrono::DateTime::parse_from_rfc3339(requested_at)
        .map(|requested| requested <= now - chrono::Duration::days(TABLE_DELETE_GRACE_DAYS))
        .unwrap_or(false)
}

/// Permanently remove a table only after its requested 30-day recovery window.
/// At that point its archived layout references no longer block data removal.
pub async fn purge_table(repo: &ClientRepository, id: &str, confirm_name: &str, actor: Option<&str>, role: &str) -> Result<(), OpError> {
    if role != "admin" {
        return Err(OpError::Forbidden("Only an administrator can delete a table permanently".into()));
    }
    let table = load_table(repo, id).await?.ok_or_else(|| OpError::NotFound("Table not found".into()))?;
    if table.archived_at.is_none() || table.deletion_requested_at.is_none() {
        return Err(OpError::Conflict("Request table deletion before permanent removal".into()));
    }
    if confirm_name.trim() != table.name {
        return Err(OpError::Invalid("Type the table's name exactly to delete it".into()));
    }
    let requested_at = table.deletion_requested_at.clone().unwrap_or_default();
    if !table_deletion_is_due(&requested_at, chrono::Utc::now()) {
        return Err(OpError::Conflict("The table is retained for 30 days after deletion is requested".into()));
    }
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(TABLE_DELETE_GRACE_DAYS)).to_rfc3339();
    let detail = json!({"name": table.name, "kind": table.kind});
    tx(repo, &[
        audit_stmt(actor, "table.purge", Some(id), Some(&table.name), &detail),
        st("DELETE FROM data_unique_keys WHERE table_id = ?1", vec![DVal::t(id)]),
        st("DELETE FROM data_records WHERE table_id = ?1", vec![DVal::t(id)]),
        st("DELETE FROM data_report_events WHERE table_id = ?1", vec![DVal::t(id)]),
        st("DELETE FROM layout_field_bindings WHERE table_id = ?1", vec![DVal::t(id)]),
        st_expect("DELETE FROM data_tables WHERE id = ?1 AND archived_at IS NOT NULL AND deletion_requested_at = ?2 AND deletion_requested_at <= ?3", vec![DVal::t(id), DVal::t(&requested_at), DVal::t(&cutoff)]),
    ]).await.map_err(|e| tx_err(e, "Table"))?;
    if let Err(error) = repo.record_audit_event(actor, Some(role), "table.purge", Some(&table.name), "success", Some(&detail.to_string()), &now()).await {
        log::warn!("table purge audit event: {error}");
    }
    Ok(())
}

/// Purge due deletion requests in bounded batches; retry failed rows next cycle.
pub async fn purge_expired_tables(repo: &ClientRepository) -> Result<u64, OpError> {
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(TABLE_DELETE_GRACE_DAYS)).to_rfc3339();
    let rows = q(repo, "SELECT id FROM data_tables WHERE deletion_requested_at IS NOT NULL AND deletion_requested_at <= ?1 ORDER BY deletion_requested_at LIMIT 100", &[DVal::t(&cutoff)]).await?;
    let mut purged = 0;
    for row in rows {
        let id = row[0].s();
        let Some(table) = load_table(repo, &id).await? else { continue };
        match purge_table(repo, &id, &table.name, Some("system"), "admin").await {
            Ok(()) => purged += 1,
            Err(error) => log::warn!("automatic table purge deferred for {id}: {error}"),
        }
    }
    Ok(purged)
}

#[derive(Clone, Debug)]
pub struct CheckinSpec {
    pub scan_widget_id: String,
    pub open_table_id: String,
    pub device_key: String,
    pub name_key: String,
    pub directory_table_id: String,
    pub device_name_key: String,
    pub show_keys: Vec<String>,
}

fn prop_str(props: &Value, key: &str) -> String {
    props.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string()
}

pub fn checkin_spec_from_widget(widget: &Value) -> Option<CheckinSpec> {
    let props = widget.get("props")?;
    let open_table_id = prop_str(props, "open_table_id");
    let device_key = prop_str(props, "device_key");
    if open_table_id.is_empty() || !valid_key(&device_key) {
        return None;
    }
    Some(CheckinSpec {
        scan_widget_id: prop_str(props, "scan_widget_id"),
        open_table_id,
        device_key,
        name_key: prop_str(props, "name_key"),
        directory_table_id: prop_str(props, "directory_table_id"),
        device_name_key: prop_str(props, "device_name_key"),
        show_keys: string_list(props, "show_keys", 12),
    })
}

fn device_match_sql(open_only: bool) -> String {
    let expr = jsonb_text(2);
    let mut sql = format!(
        "SELECT id, collected_at, values_json FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL AND lower(coalesce({expr}, '')) = lower(?3)"
    );
    if open_only {
        sql.push_str(" AND closed_at IS NULL");
    }
    sql.push_str(" ORDER BY collected_at DESC LIMIT 1");
    sql
}

async fn device_row(repo: &ClientRepository, table_id: &str, device_key: &str, code: &str, open_only: bool) -> Result<Option<(String, String, Map<String, Value>)>, String> {
    if table_id.is_empty() || !valid_key(device_key) || code.is_empty() {
        return Ok(None);
    }
    let rows = q(repo, &device_match_sql(open_only), &[DVal::t(table_id), DVal::t(device_key), DVal::t(code)]).await?;
    let Some(row) = rows.into_iter().next() else { return Ok(None) };
    let values = row[2].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    Ok(Some((row[0].s(), row[1].s(), values)))
}

async fn directory_device(repo: &ClientRepository, table_id: &str, code: &str) -> Result<Option<Map<String, Value>>, String> {
    if table_id.is_empty() {
        return Ok(None);
    }
    let Some(table) = load_table(repo, table_id).await? else { return Ok(None) };
    if table.archived_at.is_some() {
        return Ok(None);
    }
    let fields = load_fields(repo, table_id).await?;
    let key = table.key_field_id.as_deref().and_then(|id| fields.iter().find(|f| f.id == id)).map(|f| f.key.clone())
        .or_else(|| fields.iter().find(|f| f.unique && f.visible()).map(|f| f.key.clone()));
    let Some(key) = key else { return Ok(None) };
    Ok(device_row(repo, table_id, &key, code, false).await?.map(|(_, _, values)| values))
}

fn display_columns(show: &[String], sources: &[&Map<String, Value>]) -> Map<String, Value> {
    let mut out = Map::new();
    for key in show {
        for source in sources {
            if let Some(text) = source.get(key).and_then(plain) {
                out.insert(key.clone(), json!(text));
                break;
            }
        }
    }
    out
}

pub async fn lookup_checkin(repo: &ClientRepository, spec: &CheckinSpec, code: &str) -> Result<Value, String> {
    let code = code.trim();
    if code.is_empty() || code.chars().count() > 80 || code.chars().any(char::is_control) {
        return Ok(json!({"status": "unknown"}));
    }
    let directory = directory_device(repo, &spec.directory_table_id, code).await?;
    if let Some((id, since, values)) = device_row(repo, &spec.open_table_id, &spec.device_key, code, true).await? {
        let name = if spec.name_key.is_empty() { None } else { values.get(&spec.name_key).and_then(plain) };
        let device = directory.as_ref().and_then(|row| {
            let key = if spec.device_name_key.is_empty() { None } else { Some(spec.device_name_key.as_str()) };
            key.and_then(|k| row.get(k).and_then(plain))
        }).or_else(|| values.get(&spec.device_name_key).and_then(plain));
        let sources: Vec<&Map<String, Value>> = directory.iter().chain(std::iter::once(&values)).collect();
        return Ok(json!({
            "status": "checked_out",
            "name": name.unwrap_or_default(),
            "since": since,
            "device": device.unwrap_or_default(),
            "record_id": id,
            "columns": display_columns(&spec.show_keys, &sources),
        }));
    }
    let known_checkout = device_row(repo, &spec.open_table_id, &spec.device_key, code, false).await?.is_some();
    if directory.is_some() || known_checkout {
        let device = directory.as_ref().and_then(|row| {
            if spec.device_name_key.is_empty() { None } else { row.get(&spec.device_name_key).and_then(plain) }
        }).unwrap_or_default();
        let sources: Vec<&Map<String, Value>> = directory.iter().collect();
        return Ok(json!({
            "status": "not_checked_out",
            "device": device,
            "columns": display_columns(&spec.show_keys, &sources),
        }));
    }
    Ok(json!({"status": "unknown"}))
}

fn scanned_code(snapshot: &Value, spec: &CheckinSpec, values: &Map<String, Value>, widget_values: &Map<String, Value>) -> Option<String> {
    if let Some(text) = widget_values.get(&spec.scan_widget_id).and_then(plain) {
        return Some(text);
    }
    let widgets = snapshot.get("widgets")?.as_array()?;
    let scan = widgets.iter().find(|w| w.get("id").and_then(Value::as_str) == Some(spec.scan_widget_id.as_str()))?;
    let field_id = scan.get("props")?.get("data_field_id")?.as_str()?;
    let fields = snapshot.get("data_capture")?.get("fields")?.as_array()?;
    let key = fields.iter().find(|f| f.get("id").and_then(Value::as_str) == Some(field_id))?.get("key")?.as_str()?;
    values.get(key).and_then(plain)
}

/// Close the open checkout a check-in scan matched. The record must belong to
/// the published widget's checkout table and its device field must equal the scan.
pub async fn close_checkin_entry(
    repo: &ClientRepository,
    snapshot: &Value,
    record_id: &str,
    values: &Map<String, Value>,
    widget_values: &Map<String, Value>,
) -> Result<bool, String> {
    let Some(widgets) = snapshot.get("widgets").and_then(Value::as_array) else { return Ok(false) };
    for widget in widgets {
        let kind = widget.get("widget_type").or_else(|| widget.get("type")).and_then(Value::as_str);
        if kind != Some("checkin-lookup") {
            continue;
        }
        let Some(spec) = checkin_spec_from_widget(widget) else { continue };
        let Some(scanned) = scanned_code(snapshot, &spec, values, widget_values) else { continue };
        let rows = q(repo, "SELECT values_json, closed_at, deleted_at, table_id FROM data_records WHERE id = ?1", &[DVal::t(record_id)]).await?;
        let Some(row) = rows.first() else { continue };
        if row[3].s() != spec.open_table_id || row[1].text().is_some() || row[2].text().is_some() {
            continue;
        }
        let stored: Map<String, Value> = row[0].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let device = stored.get(&spec.device_key).and_then(plain).unwrap_or_default();
        if !device.eq_ignore_ascii_case(scanned.trim()) {
            continue;
        }
        x(repo, "UPDATE data_records SET closed_at = ?1 WHERE id = ?2 AND table_id = ?3 AND closed_at IS NULL AND deleted_at IS NULL", &[DVal::t(now()), DVal::t(record_id), DVal::t(&spec.open_table_id)]).await?;
        return Ok(true);
    }
    Ok(false)
}

#[derive(Clone, Debug)]
pub struct DropdownOptions {
    pub table_id: String,
    pub value_key: String,
    pub label_key: String,
    pub sort: String,
    pub dedupe: bool,
    pub hide_filled: bool,
    pub filter_mode: String,
    pub filled_key: String,
    pub filter_op: String,
    pub filter_value: String,
    pub filter_invert: bool,
}

/// `all`, `hide_filled`, `only_filled`, or `match_value`. Unset/empty `options_filter_mode`
/// keeps the legacy checkbox: `options_hide_filled` means hide filled rows.
/// The editor defaults new drop-downs to `match_value`, but an unset mode with no
/// saved hide flag still means show every row so older layouts stay unchanged.
fn dropdown_filter_mode(props: &Value) -> &'static str {
    match props.get("options_filter_mode").and_then(Value::as_str).unwrap_or("").trim() {
        "hide_filled" => "hide_filled",
        "only_filled" => "only_filled",
        "match_value" => "match_value",
        "all" => "all",
        _ if props.get("options_hide_filled").and_then(Value::as_bool).unwrap_or(false) => "hide_filled",
        _ => "all",
    }
}

pub fn dropdown_options_from_widget(widget: &Value) -> Option<DropdownOptions> {
    let props = widget.get("props")?;
    if props.get("options_from").and_then(Value::as_str) != Some("table") {
        return None;
    }
    let table_id = props.get("options_table_id").and_then(Value::as_str).unwrap_or("").trim();
    let value_key = props.get("options_value_key").and_then(Value::as_str).unwrap_or("").trim();
    if table_id.is_empty() || !valid_key(value_key) {
        return None;
    }
    if table_id.len() > 64 || !table_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    let label_key = props.get("options_label_key").and_then(Value::as_str).unwrap_or("").trim();
    let label_key = if valid_key(label_key) { label_key.to_string() } else { String::new() };
    let sort = match props.get("options_sort").and_then(Value::as_str) {
        Some("value") => "value",
        Some("label") => "label",
        _ => "natural",
    };
    let filled_key = props.get("options_filled_key").and_then(Value::as_str).unwrap_or("").trim();
    let requested = dropdown_filter_mode(props);
    let filter_op = FilterOp::parse(props.get("options_filter_op").and_then(Value::as_str).unwrap_or("equals"));
    let filter_value = props
        .get("options_filter_value")
        .and_then(Value::as_str)
        .and_then(row_filter::sanitize_filter_value)
        .unwrap_or_default();
    let filter_invert = props.get("options_filter_invert").and_then(Value::as_bool).unwrap_or(false);
    let filter_mode = if (requested == "hide_filled" || requested == "only_filled") && valid_key(filled_key) {
        requested
    } else if requested == "match_value" && valid_key(filled_key) && (!filter_op.needs_value() || !filter_value.is_empty()) {
        "match_value"
    } else {
        "all"
    };
    let hide_filled = filter_mode == "hide_filled";
    Some(DropdownOptions {
        table_id: table_id.to_string(),
        value_key: value_key.to_string(),
        label_key,
        sort: sort.to_string(),
        dedupe: props.get("options_dedupe").and_then(Value::as_bool).unwrap_or(true),
        hide_filled,
        filter_mode: filter_mode.to_string(),
        filled_key: if filter_mode == "all" { String::new() } else { filled_key.to_string() },
        filter_op: if filter_mode == "match_value" { filter_op.as_str().to_string() } else { "equals".into() },
        filter_value: if filter_mode == "match_value" { filter_value } else { String::new() },
        filter_invert: filter_mode == "match_value" && filter_invert,
    })
}

fn doc_text(doc: &Value, key: &str) -> String {
    doc.get(key).and_then(plain).unwrap_or_default()
}

fn natural_rank(value: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = value.to_lowercase().chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let digits: String = chars[start..i].iter().collect();
            out.push_str(&format!("{:0>12}", digits));
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Value/label pairs for a table-backed dropdown. Other columns stay on the server.
pub async fn dropdown_options(repo: &ClientRepository, spec: &DropdownOptions) -> Result<Vec<Value>, String> {
    if spec.table_id.is_empty() || spec.value_key.is_empty() {
        return Ok(Vec::new());
    }
    let Some(table) = load_table(repo, &spec.table_id).await? else { return Ok(Vec::new()) };
    if table.archived_at.is_some() {
        return Ok(Vec::new());
    }
    let fields = load_fields(repo, &table.id).await?;
    let visible = |key: &str| fields.iter().any(|f| f.visible() && f.key == key);
    if !visible(&spec.value_key) {
        return Ok(Vec::new());
    }
    let label_key = if !spec.label_key.is_empty() && visible(&spec.label_key) { spec.label_key.as_str() } else { "" };
    let filtering = spec.filter_mode != "all" || spec.hide_filled;
    if filtering {
        if spec.filled_key.is_empty() || !visible(&spec.filled_key) {
            return Ok(Vec::new());
        }
    }
    // JSON false is available (a returned laptop). JSON true is filled.
    // Other types keep the historical rule: null or empty/whitespace text is empty.
    // hide_filled / only_filled / match_value share the row-filter helper.
    let (op, value, invert) = match spec.filter_mode.as_str() {
        "hide_filled" => (FilterOp::Filled, String::new(), true),
        "only_filled" => (FilterOp::Filled, String::new(), false),
        "match_value" => (FilterOp::parse(&spec.filter_op), spec.filter_value.clone(), spec.filter_invert),
        _ if spec.hide_filled => (FilterOp::Filled, String::new(), true),
        _ => (FilterOp::Equals, String::new(), false),
    };
    let mut sql = String::from(
        "SELECT values_json FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL \
        AND trim(coalesce((CASE WHEN left(ltrim(values_json), 1) = '{' THEN values_json::jsonb ELSE '{}'::jsonb END ->> ?2), '')) <> ''",
    );
    let mut params = vec![DVal::t(&spec.table_id), DVal::t(&spec.value_key)];
    if filtering {
        params.push(DVal::t(&spec.filled_key));
        let key_idx = params.len();
        params.push(DVal::t(&value));
        let value_idx = params.len();
        params.push(DVal::t(op.as_str()));
        let op_idx = params.len();
        params.push(DVal::t(row_filter::invert_flag(invert)));
        let invert_idx = params.len();
        sql.push_str(" AND ");
        sql.push_str(&row_filter::sql_predicate(row_filter::values_json_doc(), key_idx, value_idx, op_idx, invert_idx));
    }
    sql.push_str(" LIMIT 2000");
    let rows = q(repo, &sql, &params).await?;
    let mut options: Vec<(String, String)> = Vec::new();
    for row in rows {
        let doc: Value = row[0].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        let value = doc_text(&doc, &spec.value_key);
        if value.is_empty() {
            continue;
        }
        let label = if label_key.is_empty() { value.clone() } else {
            let label = doc_text(&doc, label_key);
            if label.is_empty() { value.clone() } else { label }
        };
        options.push((value, label));
    }
    options.sort_by(|a, b| {
        let (left, right) = match spec.sort.as_str() {
            "label" => (natural_rank(&a.1), natural_rank(&b.1)),
            "value" => (a.0.to_lowercase(), b.0.to_lowercase()),
            _ => (natural_rank(&a.0), natural_rank(&b.0)),
        };
        left.cmp(&right).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
    });
    if spec.dedupe {
        let mut seen = HashSet::new();
        options.retain(|(value, _)| seen.insert(value.to_lowercase()));
    }
    options.truncate(500);
    Ok(options.into_iter().map(|(value, label)| json!({"value": value, "label": label})).collect())
}

fn cell_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(true) => "Yes".into(),
        Value::Bool(false) => "No".into(),
        Value::Object(map) => map.get("name").map(cell_text).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Lock the matching directory row and write the patch in one statement.
/// A second kiosk waits on the row, then sees the value the first one stored.
pub async fn apply_kiosk_update(
    repo: &ClientRepository,
    payload: &super::SubmitPayload,
    verified: bool,
    client_address: Option<&str>,
    revision: i64,
    capture: &Value,
    table: &TableRow,
    fields: &[super::FieldSpec],
) -> Result<super::SubmitOutcome, axum::response::Response> {
    use super::{FieldError, SubmitOutcome};
    let bad = |code: StatusCode, msg: String| (code, Json(json!({"error": msg}))).into_response();
    let Some(update) = capture.get("row_update").and_then(|v| serde_json::from_value::<super::RowUpdate>(v.clone()).ok()) else {
        return Err(bad(StatusCode::CONFLICT, "This layout does not update a row".into()));
    };
    if table.archived_at.is_some() {
        return Err(bad(StatusCode::CONFLICT, "The table for this layout is not available".into()));
    }
    let widget_keys = capture.get("widget_keys").and_then(Value::as_object);
    let from_widget = payload.widget_values.get(&update.match_widget_id).map(cell_text).filter(|s| !s.is_empty());
    let from_key = widget_keys
        .and_then(|keys| keys.get(&update.match_widget_id))
        .and_then(Value::as_str)
        .and_then(|key| payload.values.get(key))
        .map(cell_text)
        .filter(|s| !s.is_empty());
    let from_column = payload.values.get(&update.match_key).map(cell_text).filter(|s| !s.is_empty());
    let match_value = from_widget.or(from_key).or(from_column).unwrap_or_default();
    if match_value.is_empty() || match_value.chars().count() > 200 {
        return Err(bad(StatusCode::UNPROCESSABLE_ENTITY, "Choose a value before submitting".into()));
    }
    let mut patch = Map::new();
    let mut errors = Vec::new();
    for field in fields.iter().filter(|f| f.visible()) {
        let Some(raw) = payload.values.get(&field.key) else { continue };
        if update.clear_keys.iter().any(|k| k == &field.key) {
            continue;
        }
        match super::validate_value(field, raw) {
            Ok(Value::Null) => {}
            Ok(value) => { patch.insert(field.key.clone(), value); }
            Err(message) => errors.push(FieldError { key: field.key.clone(), label: field.label.clone(), message }),
        }
    }
    if !errors.is_empty() {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": "Please check the highlighted fields", "errors": errors}))).into_response());
    }
    for key in &update.clear_keys {
        if fields.iter().any(|f| f.visible() && &f.key == key) {
            patch.insert(key.clone(), json!(""));
        }
    }
    // Fixed values win over widget writes and clears. The occupied check in
    // the update statement still refuses a guarded row before any write.
    for (key, raw) in &update.set_values {
        if key == &update.match_key {
            continue;
        }
        let Some(field) = fields.iter().find(|f| f.visible() && &f.key == key) else { continue };
        match super::validate_value(field, raw) {
            Ok(Value::Null) => {
                patch.insert(key.clone(), json!(""));
            }
            Ok(value) => {
                patch.insert(key.clone(), value);
            }
            Err(message) => errors.push(FieldError { key: field.key.clone(), label: field.label.clone(), message }),
        }
    }
    if !errors.is_empty() {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": "Please check the highlighted fields", "errors": errors}))).into_response());
    }
    if !update.stamp_key.is_empty() {
        if let Some(field) = fields.iter().find(|f| f.visible() && f.key == update.stamp_key) {
            let stamp = payload.collected_at.clone().unwrap_or_else(now);
            match super::validate_value(field, &json!(stamp)) {
                Ok(Value::Null) => {}
                Ok(value) => { patch.insert(field.key.clone(), value); }
                Err(_) if field.field_type == "text" || field.field_type == "long_text" => {
                    patch.insert(field.key.clone(), json!(stamp));
                }
                Err(message) => {
                    return Err((StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": "Please check the highlighted fields", "errors": [FieldError { key: field.key.clone(), label: field.label.clone(), message }] }))).into_response());
                }
            }
        }
    }
    let log_table = update.log_table_id.clone().unwrap_or_default();
    let (log_version, log_values) = if log_table.is_empty() {
        (0, Map::new())
    } else {
        match load_table(repo, &log_table).await {
            Ok(Some(log)) if log.archived_at.is_none() => {
                let log_fields = load_fields(repo, &log.id).await.unwrap_or_default();
                let mut kept = Map::new();
                for (key, value) in &patch {
                    if log_fields.iter().any(|f| f.visible() && &f.key == key) {
                        kept.insert(key.clone(), value.clone());
                    }
                }
                if kept.is_empty() {
                    kept.insert(update.match_key.clone(), json!(match_value));
                }
                (log.schema_version, kept)
            }
            _ => (0, Map::new()),
        }
    };
    let log_table = if log_values.is_empty() && log_version == 0 { String::new() } else { log_table };
    let patch_for_report = patch.clone();
    let log_values_for_report = log_values.clone();
    let log_table_for_report = log_table.clone();
    let detail = json!({
        "submission_id": payload.id,
        "match_key": update.match_key,
        "match_value": match_value,
        "fields": patch.keys().collect::<Vec<_>>(),
        "client_id": payload.client_id,
        "layout_id": payload.layout_id,
    });
    let sql = "WITH prior AS ( \
            SELECT 1 AS hit FROM data_audit \
            WHERE action = 'record.kiosk_update' AND table_id = ?1 \
              AND (CASE WHEN left(ltrim(detail_json), 1) = '{' THEN detail_json::jsonb ELSE '{}'::jsonb END ->> 'submission_id') = ?2 \
            LIMIT 1 \
        ), locked AS ( \
            SELECT id, (CASE WHEN left(ltrim(values_json), 1) = '{' THEN values_json::jsonb ELSE '{}'::jsonb END) AS doc \
            FROM data_records \
            WHERE table_id = ?1 AND deleted_at IS NULL AND NOT EXISTS (SELECT 1 FROM prior) \
              AND lower(trim(coalesce((CASE WHEN left(ltrim(values_json), 1) = '{' THEN values_json::jsonb ELSE '{}'::jsonb END ->> ?3), ''))) = lower(?4) \
            ORDER BY received_at DESC, id DESC \
            LIMIT 1 \
            FOR UPDATE \
        ), decided AS ( \
            SELECT id, doc, CASE \
                WHEN ?5 = '1' OR ?6 = '' THEN 'update' \
                WHEN jsonb_typeof(doc -> ?6) = 'boolean' THEN CASE WHEN doc -> ?6 = 'true'::jsonb THEN 'occupied' ELSE 'update' END \
                WHEN trim(coalesce(doc ->> ?6, '')) = '' THEN 'update' \
                ELSE 'occupied' END AS action \
            FROM locked \
        ), updated AS ( \
            UPDATE data_records r \
            SET values_json = (d.doc || ((?7)::text)::jsonb)::text, received_at = ?8, \
                client_id = CASE WHEN r.client_id IS DISTINCT FROM ?15 THEN ?15 ELSE r.client_id END \
            FROM decided d \
            WHERE r.id = d.id AND d.action = 'update' \
            RETURNING r.id \
        ), logged AS ( \
            INSERT INTO data_records (id, table_id, schema_version, layout_id, layout_revision, values_json, extras_json, client_id, client_address, session_id, consent_version, collected_at, received_at, source, verified, legacy_ids, deleted_at) \
            SELECT ?9, ?10, ?11, ?12, ?13, ?14, NULL, ?15, ?16, NULL, NULL, ?17, ?8, 'player', ?18, NULL, NULL \
            WHERE ?10 <> '' AND EXISTS (SELECT 1 FROM updated) \
            RETURNING id \
        ), audited AS ( \
            INSERT INTO data_audit (id, at, actor, action, table_id, target, detail_json) \
            SELECT ?19, ?8, ?20, 'record.kiosk_update', ?1, u.id, ?21 \
            FROM updated u \
            RETURNING id \
        ) \
        SELECT CASE \
            WHEN EXISTS (SELECT 1 FROM prior) THEN 'duplicate' \
            WHEN NOT EXISTS (SELECT 1 FROM locked) THEN 'missing' \
            WHEN EXISTS (SELECT 1 FROM updated) THEN 'updated' \
            ELSE 'occupied' END, \
            coalesce((SELECT id FROM updated), ''), \
            coalesce((SELECT id FROM logged), ''), \
            coalesce((SELECT doc::text FROM locked), '')";
    let rows = match q(repo, sql, &[
        DVal::t(&table.id),
        DVal::t(&payload.id),
        DVal::t(&update.match_key),
        DVal::t(&match_value),
        DVal::t(if update.on_occupied == "overwrite" { "1" } else { "0" }),
        DVal::t(&update.guard_key),
        DVal::t(Value::Object(patch).to_string()),
        DVal::t(now()),
        DVal::t(Uuid::new_v4().to_string()),
        DVal::t(&log_table),
        DVal::i(log_version),
        DVal::t(&payload.layout_id),
        DVal::i(revision),
        DVal::t(Value::Object(log_values).to_string()),
        DVal::t(&payload.client_id),
        DVal::ot(client_address),
        DVal::t(payload.collected_at.clone().unwrap_or_else(now)),
        DVal::i(verified as i64),
        DVal::t(Uuid::new_v4().to_string()),
        DVal::t(&payload.client_id),
        DVal::t(detail.to_string()),
    ]).await {
        Ok(rows) => rows,
        Err(error) => {
            log::error!("kiosk row update: {error}");
            return Err(bad(StatusCode::INTERNAL_SERVER_ERROR, "Could not update the row".into()));
        }
    };
    let status = rows.first().map(|row| row[0].s()).unwrap_or_else(|| "missing".into());
    let record_id = rows.first().map(|row| row[1].s()).unwrap_or_default();
    let logged_id = rows.first().map(|row| row[2].s()).unwrap_or_default();
    let prior_doc = rows.first().map(|row| row[3].s()).unwrap_or_default();
    match status.as_str() {
        "updated" => {
            let before: Map<String, Value> = serde_json::from_str(&prior_doc).unwrap_or_default();
            let mut after = before.clone();
            for (key, value) in &patch_for_report {
                after.insert(key.clone(), value.clone());
            }
            let touched: Vec<String> = patch_for_report.keys().cloned().collect();
            // `fields` is the published snapshot used for validation. Capture
            // reads live column settings so reporting flags apply immediately.
            let report_fields = match load_fields(repo, &table.id).await {
                Ok(live) => live,
                Err(error) => {
                    log::warn!("data reporting live fields failed for table {}: {error}", table.id);
                    Vec::new()
                }
            };
            super::reporting::capture_update_best_effort(
                repo, table, &report_fields, &record_id, Some(&payload.id), "kiosk_update", &before, &after, Some(&touched),
            ).await;
            if !log_table_for_report.is_empty() && !logged_id.is_empty() {
                if let Ok(Some(log_table_row)) = load_table(repo, &log_table_for_report).await {
                    let log_fields = load_fields(repo, &log_table_for_report).await.unwrap_or_default();
                    super::reporting::capture_insert_best_effort(
                        repo, &log_table_row, &log_fields, &logged_id, Some(&payload.id), "kiosk_log", &log_values_for_report,
                    ).await;
                }
            }
            crate::show_on_trigger::notify_table_changed(repo, &table.id).await;
            Ok(SubmitOutcome::Saved(json!({"status": "saved", "id": payload.id, "table_id": table.id, "record_id": record_id, "schema_version": table.schema_version, "layout_revision": revision})))
        }
        "duplicate" => Ok(SubmitOutcome::Duplicate(json!({"status": "duplicate", "id": payload.id, "table_id": table.id}))),
        "occupied" => Err(bad(StatusCode::CONFLICT, format!("{match_value} is already checked out"))),
        _ => Err(bad(StatusCode::CONFLICT, format!("No row matches {match_value}"))),
    }
}
