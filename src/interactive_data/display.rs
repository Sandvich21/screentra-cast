//! Published Data-table display with optional filtered row edits on interactive layouts. Player
//! requests never supply a table, columns, or predicate: only the latest published layout does.
use super::row_filter::{self, FilterOp};
use super::{load_fields, load_table, now, q, valid_key, validate_value, DVal, FieldSpec, OpError};
use crate::{
    api::{require_client_or_admin_or_player, validate_client_display_index, ClientRepository},
    auth::AuthState,
    middleware::{role_has_capability, AuthenticatedPrincipal},
    models::{Layout, Widget, WidgetType},
};
use axum::{extract::{Query, State}, http::{header, HeaderMap, StatusCode}, response::IntoResponse, Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

const MAX_COLUMNS: usize = 12;
const MAX_ROWS: i64 = 25;

#[derive(Clone, Deserialize)]
struct DisplayConfig {
    display_table_id: String,
    display_columns: Vec<String>,
    #[serde(default)]
    display_filter_key: String,
    #[serde(default)]
    display_filter_op: FilterOp,
    #[serde(default)]
    display_filter_value: String,
    #[serde(default)]
    display_filter_invert: bool,
}

fn safe_column(field: &FieldSpec) -> bool {
    field.visible() && !field.pii && !matches!(field.field_type.as_str(), "email" | "phone" | "directory_person")
}

fn config(props: &Value) -> Result<DisplayConfig, OpError> {
    let invalid = || OpError::Invalid("Data-table display needs a table and at least one display column; its row filter is optional".into());
    let mut cfg: DisplayConfig = serde_json::from_value(props.clone()).map_err(|_| invalid())?;
    cfg.display_filter_key = cfg.display_filter_key.trim().to_owned();
    cfg.display_filter_value = row_filter::sanitize_filter_value(&cfg.display_filter_value).ok_or_else(invalid)?;
    let has_filter_key = !cfg.display_filter_key.is_empty();
    let has_filter_value = !cfg.display_filter_value.is_empty();
    let needs_value = cfg.display_filter_op.needs_value();
    if cfg.display_table_id.is_empty() || cfg.display_table_id.len() > 128
        || cfg.display_columns.is_empty() || cfg.display_columns.len() > MAX_COLUMNS
        || !cfg.display_columns.iter().all(|key| valid_key(key))
        || cfg.display_columns.iter().collect::<HashSet<_>>().len() != cfg.display_columns.len()
        || (has_filter_key && !valid_key(&cfg.display_filter_key))
        || (has_filter_key && needs_value && !has_filter_value)
        || (!has_filter_key && has_filter_value)
        || cfg.display_filter_value.chars().count() > 200 || cfg.display_filter_value.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    if !has_filter_key {
        cfg.display_filter_invert = false;
        cfg.display_filter_op = FilterOp::Equals;
        cfg.display_filter_value.clear();
    }
    Ok(cfg)
}

async fn resolve(repo: &ClientRepository, props: &Value) -> Result<(DisplayConfig, Vec<String>), OpError> {
    let cfg = config(props)?;
    let table = load_table(repo, &cfg.display_table_id).await?.filter(|t| t.archived_at.is_none())
        .ok_or_else(|| OpError::Invalid("Data-table display needs an active table".into()))?;
    if table.pii_level == "sensitive" {
        return Err(OpError::Invalid("Sensitive tables cannot be shown in Data-table display".into()));
    }
    let fields = load_fields(repo, &table.id).await?;
    let field = |key: &str| fields.iter().find(|f| f.key == key && safe_column(f))
        .ok_or_else(|| OpError::Invalid("Data-table display columns and filter must be visible and non-personal".into()));
    if !cfg.display_filter_key.is_empty() { field(&cfg.display_filter_key)?; }
    let fields = cfg.display_columns.iter().map(|key| field(key).map(|f| f.label.clone())).collect::<Result<Vec<_>, _>>()?;
    Ok((cfg, fields))
}

fn props_display_only(props: &Value) -> bool {
    match props.get("display_only").and_then(Value::as_bool) {
        Some(flag) => flag,
        None => props.get("editable").and_then(Value::as_bool) != Some(true),
    }
}

fn widget_is_editable(layout: &Layout, widget_id: &str) -> bool {
    layout.interactive && layout.widgets.iter().any(|widget| {
        widget.id == widget_id
            && widget.widget_type == WidgetType::DataTableDisplay
            && !props_display_only(&widget.props)
            && widget.props.get("editable").and_then(Value::as_bool) == Some(true)
    })
}

fn display_theme(props: &Value) -> Option<&'static str> {
    match props.get("display_theme").and_then(Value::as_str).map(str::trim) {
        Some("dark") => Some("dark"),
        Some("auto") => Some("auto"),
        Some("light") => Some("light"),
        _ => None,
    }
}

fn sheet_hex_color(value: &Value) -> Option<String> {
    let raw = value.as_str()?.trim();
    let hex = raw.strip_prefix('#')?;
    if matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(format!("#{hex}"))
    } else {
        None
    }
}

fn sheet_font_family(value: &Value) -> Option<String> {
    let raw = value.as_str()?.trim();
    if raw.is_empty() || raw.len() > 160 {
        return None;
    }
    if raw.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | ',' | '\'' | '"' | '-')) {
        Some(raw.to_owned())
    } else {
        None
    }
}

fn sheet_opacity(value: &Value) -> Option<i64> {
    let n = value.as_f64().or_else(|| value.as_i64().map(|n| n as f64)).or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))?;
    if n.is_finite() {
        Some(n.round().clamp(0.0, 100.0) as i64)
    } else {
        None
    }
}

fn sheet_font_size(value: &Value) -> Option<i64> {
    let n = value.as_f64().or_else(|| value.as_i64().map(|n| n as f64)).or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))?;
    if n.is_finite() && n > 0.0 {
        Some(n.round().clamp(8.0, 72.0) as i64)
    } else {
        None
    }
}

const DATETIME_FORMATS: &[&str] = &[
    "raw", "short_datetime", "short_datetime_sec", "medium_datetime", "month_day_time",
    "datetime_24", "date_only", "date_iso", "time_12", "time_12_sec", "time_24", "custom",
];

fn sheet_datetime_tz(value: &Value) -> Option<&'static str> {
    match value.as_str().map(str::trim) {
        Some("utc") => Some("utc"),
        Some("server") => Some("server"),
        Some("local") => Some("local"),
        _ => None,
    }
}

fn sheet_display_columns(value: &Value) -> Option<Vec<String>> {
    let items = value.as_array()?;
    let keys: Vec<String> = items.iter().filter_map(Value::as_str).filter(|key| valid_key(key)).take(MAX_COLUMNS).map(str::to_owned).collect();
    if keys.is_empty() { None } else { Some(keys) }
}

fn sheet_datetime_formats(value: &Value) -> Option<Value> {
    let map = value.as_object()?;
    let mut out = serde_json::Map::new();
    for (key, item) in map {
        if !valid_key(key) {
            continue;
        }
        let Some(format) = item.as_str().map(str::trim) else { continue };
        if DATETIME_FORMATS.contains(&format) {
            out.insert(key.clone(), json!(format));
        }
    }
    if out.is_empty() { None } else { Some(Value::Object(out)) }
}

fn sheet_datetime_pattern(value: &Value) -> Option<String> {
    let raw = value.as_str()?.trim();
    if raw.is_empty() || raw.chars().count() > 80 || raw.chars().any(char::is_control) {
        None
    } else {
        Some(raw.to_owned())
    }
}

fn sheet_datetime_custom(value: &Value) -> Option<Value> {
    let map = value.as_object()?;
    let mut out = serde_json::Map::new();
    for (key, item) in map {
        if !valid_key(key) {
            continue;
        }
        if let Some(pattern) = sheet_datetime_pattern(item) {
            out.insert(key.clone(), json!(pattern));
        }
    }
    if out.is_empty() { None } else { Some(Value::Object(out)) }
}

fn player_sheet_props(props: &Value, editable: bool, display_only: bool) -> Value {
    let mut out = serde_json::Map::new();
    out.insert("rotation".into(), props.get("rotation").cloned().unwrap_or(Value::Null));
    out.insert("editable".into(), json!(editable));
    out.insert("display_only".into(), json!(display_only));
    if let Some(theme) = display_theme(props) {
        out.insert("display_theme".into(), json!(theme));
    }
    if let Some(columns) = props.get("display_columns").and_then(sheet_display_columns) {
        out.insert("display_columns".into(), json!(columns));
    }
    if let Some(formats) = props.get("display_datetime_formats").and_then(sheet_datetime_formats) {
        out.insert("display_datetime_formats".into(), formats);
    }
    if let Some(custom) = props.get("display_datetime_custom").and_then(sheet_datetime_custom) {
        out.insert("display_datetime_custom".into(), custom);
    }
    if let Some(tz) = props.get("display_datetime_tz").and_then(sheet_datetime_tz) {
        out.insert("display_datetime_tz".into(), json!(tz));
    }
    for key in ["background", "header_background", "header_color", "zebra_color", "border_color", "color"] {
        if let Some(color) = props.get(key).and_then(sheet_hex_color) {
            out.insert(key.into(), json!(color));
        }
    }
    if let Some(opacity) = props.get("opacity").and_then(sheet_opacity) {
        out.insert("opacity".into(), json!(opacity));
    }
    if let Some(size) = props.get("font_size").and_then(sheet_font_size) {
        out.insert("font_size".into(), json!(size));
    }
    if let Some(family) = props.get("font_family").or_else(|| props.get("fontFamily")).and_then(sheet_font_family) {
        out.insert("font_family".into(), json!(family));
    }
    Value::Object(out)
}

fn resolve_editable_columns(props: &Value, display_columns: &[String]) -> Vec<String> {
    let listed = props.get("display_editable_columns").and_then(Value::as_array);
    let Some(items) = listed else { return display_columns.to_vec(); };
    if items.is_empty() {
        return display_columns.to_vec();
    }
    let allowed: HashSet<&str> = items.iter().filter_map(Value::as_str).collect();
    display_columns.iter().filter(|key| allowed.contains(key.as_str())).cloned().collect()
}

/// Per-column required flags for kiosk edits. Missing or empty means none are required.
fn resolve_required_columns(props: &Value, editable_columns: &[String]) -> Vec<String> {
    let listed = props.get("display_required_columns").and_then(Value::as_array);
    let Some(items) = listed else { return Vec::new(); };
    let allowed: HashSet<&str> = items.iter().filter_map(Value::as_str).collect();
    editable_columns.iter().filter(|key| allowed.contains(key.as_str())).cloned().collect()
}

fn widget_required_blank(field: &FieldSpec, value: &Value) -> bool {
    // Yes/No columns always have a boolean once set. Required means the cell
    // cannot be saved blank/null; No is a filled value. Table-schema required
    // bools on form submit still mean "must be checked".
    if field.field_type == "bool" {
        value.is_null()
    } else {
        value.is_null()
    }
}

pub(crate) async fn validate_publish(repo: &ClientRepository, layout: &Layout, role: Option<&str>) -> Result<(), OpError> {
    for widget in layout.widgets.iter().filter(|w| w.widget_type == WidgetType::DataTableDisplay) {
        if !props_display_only(&widget.props)
            && widget.props.get("editable").and_then(Value::as_bool) == Some(true)
            && !layout.interactive
        {
            return Err(OpError::Invalid("Editable Data-table widgets require an interactive layout".into()));
        }
        if !role.is_some_and(|r| role_has_capability(r, "data_view")) {
            return Err(OpError::Forbidden("Publishing Data-table display requires permission to view data tables".into()));
        }
        resolve(repo, &widget.props).await?;
    }
    Ok(())
}

pub(crate) fn player_widgets(snapshot: &Value) -> impl Iterator<Item = Widget> + '_ {
    snapshot["widgets"].as_array().into_iter().flatten().filter_map(|item| {
        if item["widget_type"] != "data-table-display" { return None; }
        let mut widget = serde_json::from_value::<Widget>(item.clone()).ok()?;
        let interactive = snapshot["interactive"].as_bool() == Some(true);
        let display_only = props_display_only(&widget.props) || !interactive;
        let editable = interactive
            && !display_only
            && widget.props.get("editable").and_then(Value::as_bool) == Some(true);
        widget.props = player_sheet_props(&widget.props, editable, display_only);
        Some(widget)
    })
}

async fn read(repo: &ClientRepository, layout: &Layout, widget_id: &str) -> Result<Json<Value>, OpError> {
    let widget = layout.widgets.iter().find(|w| w.id == widget_id && w.widget_type == WidgetType::DataTableDisplay)
        .ok_or_else(|| OpError::NotFound("Data-table display widget not found".into()))?;
    let (cfg, columns) = resolve(repo, &widget.props).await?;
    let editable = widget_is_editable(layout, widget_id);
    let editable_columns = if editable { resolve_editable_columns(&widget.props, &cfg.display_columns) } else { Vec::new() };
    let required_columns = if editable { resolve_required_columns(&widget.props, &editable_columns) } else { Vec::new() };
    let all_fields = load_fields(repo, &cfg.display_table_id).await?;
    let column_keys = cfg.display_columns.clone();
    let column_types: Vec<String> = cfg.display_columns.iter().map(|key| {
        all_fields.iter().find(|field| field.key == *key).map(|field| field.field_type.clone()).unwrap_or_default()
    }).collect();
    let fields = if editable {
        cfg.display_columns.iter().filter_map(|key| all_fields.iter().find(|field| field.key == *key && safe_column(field)))
            .map(|field| json!({"key":field.key,"label":field.label,"type":field.field_type,"required":field.required,"config":field.config}))
            .collect::<Vec<_>>()
    } else { Vec::new() };
    let predicate = row_filter::sql_predicate("doc", 2, 3, 6, 7);
    let sql = format!("SELECT id, received_at, (SELECT jsonb_object_agg(key, value)::text FROM jsonb_each(doc) WHERE key = ANY(string_to_array(?5, ','))) FROM (SELECT CASE WHEN left(ltrim(values_json), 1) = '{{' THEN values_json::jsonb ELSE '{{}}'::jsonb END AS doc, received_at, id FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL) records WHERE (?2 = '' OR {predicate}) ORDER BY received_at DESC, id DESC LIMIT ?4");
    let matches = q(repo, &sql, &[
        DVal::t(&cfg.display_table_id),
        DVal::t(&cfg.display_filter_key),
        DVal::t(&cfg.display_filter_value),
        DVal::i(MAX_ROWS),
        DVal::t(cfg.display_columns.join(",")),
        DVal::t(cfg.display_filter_op.as_str()),
        DVal::t(row_filter::invert_flag(cfg.display_filter_invert)),
    ]).await?;
    let record_ids: Vec<String> = matches.iter().map(|row| row[0].s()).collect();
    let row_versions: Vec<String> = matches.iter().map(|row| row[1].s()).collect();
    let raw_rows: Vec<Vec<Value>> = matches.iter().map(|row| {
        let values: Value = serde_json::from_str(&row[2].s()).unwrap_or(Value::Null);
        cfg.display_columns.iter().map(|key| values.get(key).cloned().unwrap_or(Value::Null)).collect()
    }).collect();
    let rows: Vec<Vec<String>> = raw_rows.iter().map(|row| row.iter().map(display_cell).collect()).collect();
    if editable {
        Ok(Json(json!({"columns": columns, "column_keys": column_keys, "column_types": column_types, "rows": rows, "raw_rows": raw_rows, "record_ids": record_ids, "row_versions": row_versions, "edit_fields": fields, "editable_columns": editable_columns, "required_columns": required_columns, "table_id": cfg.display_table_id})))
    } else {
        Ok(Json(json!({"columns": columns, "column_keys": column_keys, "column_types": column_types, "rows": rows, "record_ids": record_ids, "table_id": cfg.display_table_id})))
    }
}

#[cfg(test)]
mod edit_gate_tests {
    use super::*;

    fn layout(interactive: bool, editable: bool) -> Layout {
        serde_json::from_value(json!({
            "id": "layout-1", "name": "Test", "interactive": interactive,
            "widgets": [{"id":"table-1", "widget_type":"data-table-display", "x":0,"y":0,"w":50,"h":30,"z":0,"props":{"editable":editable}}]
        })).unwrap()
    }

    #[tokio::test]
    async fn row_update_is_filtered_versioned_audited_and_attributed() {
        use crate::interactive_data::{create_table, FieldInput, NewTable};
        let repo = crate::test_db::repo().await;
        let (table, fields) = create_table(&repo, NewTable {
            name: "Editable display fixture", description: None,
            fields: vec![
                FieldInput { label: Some("Name".into()), field_type: Some("text".into()), required: Some(true), ..Default::default() },
                FieldInput { label: Some("Department".into()), field_type: Some("text".into()), ..Default::default() },
            ],
            source: "test", template_id: None, pii_level: None, slug: None, id: None,
            kind: "submissions", key_field: None,
        }, None).await.unwrap();
        let name_key = fields.iter().find(|field| field.label == "Name").unwrap().key.clone();
        let department_key = fields.iter().find(|field| field.label == "Department").unwrap().key.clone();
        let cfg = DisplayConfig {
            display_table_id: table.id.clone(),
            display_columns: vec![name_key.clone(), department_key.clone()],
            display_filter_key: department_key.clone(),
            display_filter_op: FilterOp::Equals,
            display_filter_value: "Science".into(),
            display_filter_invert: false,
        };
        let at = now();
        let id = uuid::Uuid::new_v4().to_string();
        let values = serde_json::to_string(&BTreeMap::from([
            (name_key.clone(), json!("Original")), (department_key.clone(), json!("Science")),
        ])).unwrap();
        crate::interactive_data::x(&repo, "INSERT INTO data_records (id,table_id,schema_version,values_json,collected_at,received_at,source,verified) VALUES (?1,?2,1,?3,?4,?4,'player',1)", &[
            DVal::t(&id), DVal::t(&table.id), DVal::t(values), DVal::t(&at),
        ]).await.unwrap();
        let payload = PlayerEditPayload {
            record_id: id.clone(), expected_received_at: at.clone(),
            values: BTreeMap::from([(name_key.clone(), json!("Updated"))]),
        };
        let updated_at = apply_player_edit(&repo, &cfg, &fields, &payload, "player-new", &cfg.display_columns, &[]).await.unwrap();
        let saved = q(&repo, "SELECT values_json, client_id, received_at FROM data_records WHERE id = ?1", &[DVal::t(&id)]).await.unwrap();
        let saved_values: Value = serde_json::from_str(&saved[0][0].s()).unwrap();
        assert_eq!(saved_values[&name_key], "Updated");
        assert_eq!(saved[0][1].s(), "player-new");
        assert_eq!(saved[0][2].s(), updated_at);
        let audit = q(&repo, "SELECT actor, action FROM data_audit WHERE target = ?1", &[DVal::t(&id)]).await.unwrap();
        assert_eq!(audit[0][0].s(), "player-new");
        assert_eq!(audit[0][1].s(), "record.display_update");
        assert!(matches!(apply_player_edit(&repo, &cfg, &fields, &payload, "player-next", &cfg.display_columns, &[]).await, Err(OpError::Conflict(_))));

        let other_id = uuid::Uuid::new_v4().to_string();
        let other_values = serde_json::to_string(&BTreeMap::from([
            (name_key.clone(), json!("Outside")), (department_key.clone(), json!("Arts")),
        ])).unwrap();
        let other_at = now();
        crate::interactive_data::x(&repo, "INSERT INTO data_records (id,table_id,schema_version,values_json,collected_at,received_at,source,verified) VALUES (?1,?2,1,?3,?4,?4,'player',1)", &[
            DVal::t(&other_id), DVal::t(&table.id), DVal::t(other_values), DVal::t(&other_at),
        ]).await.unwrap();
        let outside = PlayerEditPayload {
            record_id: other_id.clone(), expected_received_at: other_at.clone(),
            values: BTreeMap::from([(name_key.clone(), json!("Nope"))]),
        };
        assert!(matches!(apply_player_edit(&repo, &cfg, &fields, &outside, "player-next", &cfg.display_columns, &[]).await, Err(OpError::Conflict(_))));
        let unfiltered = DisplayConfig {
            display_table_id: cfg.display_table_id.clone(), display_columns: cfg.display_columns.clone(),
            display_filter_key: String::new(), display_filter_op: FilterOp::Equals, display_filter_value: String::new(),
            display_filter_invert: false,
        };
        let unfiltered_edit = PlayerEditPayload {
            record_id: other_id, expected_received_at: other_at,
            values: BTreeMap::from([(name_key.clone(), json!("Outside edited"))]),
        };
        apply_player_edit(&repo, &unfiltered, &fields, &unfiltered_edit, "player-next", &unfiltered.display_columns, &[]).await.unwrap();
        let unfiltered_saved = q(&repo, "SELECT values_json FROM data_records WHERE id = ?1", &[DVal::t(&unfiltered_edit.record_id)]).await.unwrap();
        let unfiltered_values: Value = serde_json::from_str(&unfiltered_saved[0][0].s()).unwrap();
        assert_eq!(unfiltered_values[&name_key], "Outside edited");
    }

    #[tokio::test]
    async fn display_edit_captures_reported_column_changes() {
        use crate::interactive_data::{create_table, load_fields, FieldInput, NewTable};
        let repo = crate::test_db::repo().await;
        let (table, fields) = create_table(&repo, NewTable {
            name: "Display reports", description: None,
            fields: vec![
                FieldInput { label: Some("Name".into()), field_type: Some("text".into()), config: Some(json!({"reporting": true})), ..Default::default() },
            ],
            source: "test", template_id: None, pii_level: None, slug: None, id: None,
            kind: "directory", key_field: None,
        }, None).await.unwrap();
        let name_key = fields[0].key.clone();
        let cfg = DisplayConfig {
            display_table_id: table.id.clone(),
            display_columns: vec![name_key.clone()],
            display_filter_key: String::new(),
            display_filter_op: FilterOp::Equals,
            display_filter_value: String::new(),
            display_filter_invert: false,
        };
        let at = now();
        let id = uuid::Uuid::new_v4().to_string();
        let values = serde_json::to_string(&BTreeMap::from([(name_key.clone(), json!("Original"))])).unwrap();
        crate::interactive_data::x(&repo, "INSERT INTO data_records (id,table_id,schema_version,values_json,collected_at,received_at,source,verified) VALUES (?1,?2,1,?3,?4,?4,'player',1)", &[
            DVal::t(&id), DVal::t(&table.id), DVal::t(values), DVal::t(&at),
        ]).await.unwrap();
        let payload = PlayerEditPayload {
            record_id: id.clone(), expected_received_at: at,
            values: BTreeMap::from([(name_key, json!("Updated"))]),
        };
        apply_player_edit(&repo, &cfg, &load_fields(&repo, &table.id).await.unwrap(), &payload, "player-new", &cfg.display_columns, &[]).await.unwrap();
        let events = crate::interactive_data::q(&repo, "SELECT event_kind, value_text, prev_text, source FROM data_report_events WHERE table_id = ?1", &[DVal::t(&table.id)]).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0][0].s(), "changed");
        assert_eq!(events[0][1].s(), "Updated");
        assert_eq!(events[0][2].s(), "Original");
        assert_eq!(events[0][3].s(), "display");
    }

    #[test]
    fn player_payload_only_exposes_edit_mode_for_interactive_published_widgets() {
        let snapshot = json!({"interactive":true,"widgets":[{"id":"table-1","widget_type":"data-table-display","x":0,"y":0,"w":50,"h":30,"z":0,"props":{"editable":true,"display_table_id":"private-table","display_columns":["name"],"display_theme":"dark"}}]});
        let widgets: Vec<Widget> = player_widgets(&snapshot).collect();
        assert_eq!(widgets.len(), 1);
        assert_eq!(widgets[0].props["editable"], true);
        assert_eq!(widgets[0].props["display_only"], false);
        assert_eq!(widgets[0].props["display_theme"], "dark");
        assert!(widgets[0].props.get("display_table_id").is_none());
        let normal = json!({"interactive":false,"widgets":[{"id":"table-1","widget_type":"data-table-display","x":0,"y":0,"w":50,"h":30,"z":0,"props":{"editable":true}}]});
        let widgets: Vec<Widget> = player_widgets(&normal).collect();
        assert_eq!(widgets[0].props["editable"], false);
        assert_eq!(widgets[0].props["display_only"], true);
        let display_only = json!({"interactive":true,"widgets":[{"id":"table-1","widget_type":"data-table-display","x":0,"y":0,"w":50,"h":30,"z":0,"props":{"editable":true,"display_only":true}}]});
        let widgets: Vec<Widget> = player_widgets(&display_only).collect();
        assert_eq!(widgets[0].props["editable"], false);
        assert_eq!(widgets[0].props["display_only"], true);
        assert!(widgets[0].props.get("display_theme").is_none());
    }

    #[test]
    fn player_payload_passes_sheet_style_props_and_legacy_theme() {
        let styled = json!({"interactive":true,"widgets":[{"id":"table-1","widget_type":"data-table-display","x":0,"y":0,"w":50,"h":30,"z":0,"props":{
            "editable":false,
            "display_theme":"auto",
            "rotation":15,
            "background":"#112233",
            "header_background":"#445566",
            "header_color":"#f8fafc",
            "zebra_color":"#1e293b",
            "border_color":"#94a3b8",
            "color":"#e2e8f0",
            "opacity":80,
            "font_size":18,
            "font_family":"Georgia, serif",
            "display_table_id":"private-table"
        }}]});
        let widgets: Vec<Widget> = player_widgets(&styled).collect();
        assert_eq!(widgets[0].props["display_theme"], "auto");
        assert_eq!(widgets[0].props["rotation"], 15);
        assert_eq!(widgets[0].props["background"], "#112233");
        assert_eq!(widgets[0].props["header_background"], "#445566");
        assert_eq!(widgets[0].props["header_color"], "#f8fafc");
        assert_eq!(widgets[0].props["zebra_color"], "#1e293b");
        assert_eq!(widgets[0].props["border_color"], "#94a3b8");
        assert_eq!(widgets[0].props["color"], "#e2e8f0");
        assert_eq!(widgets[0].props["opacity"], 80);
        assert_eq!(widgets[0].props["font_size"], 18);
        assert_eq!(widgets[0].props["font_family"], "Georgia, serif");
        assert!(widgets[0].props.get("display_table_id").is_none());
        let unknown = json!({"interactive":false,"widgets":[{"id":"table-1","widget_type":"data-table-display","x":0,"y":0,"w":50,"h":30,"z":0,"props":{"display_theme":"neon","background":"red","font_family":"Comic Sans; background:url(x)","opacity":"nope","font_size":-4}}]});
        let widgets: Vec<Widget> = player_widgets(&unknown).collect();
        assert!(widgets[0].props.get("display_theme").is_none());
        assert!(widgets[0].props.get("background").is_none());
        assert!(widgets[0].props.get("font_family").is_none());
        assert!(widgets[0].props.get("opacity").is_none());
        assert!(widgets[0].props.get("font_size").is_none());
    }

    #[test]
    fn player_payload_passes_datetime_display_props() {
        let styled = json!({"interactive":true,"widgets":[{"id":"table-1","widget_type":"data-table-display","x":0,"y":0,"w":50,"h":30,"z":0,"props":{
            "display_table_id":"private-table",
            "display_columns":["signout_time","asset"],
            "display_datetime_formats":{"signout_time":"time_12","asset":"nope","Bad Key":"date_only"},
            "display_datetime_custom":{"signout_time":"h:mm A","bad key":"YYYY"},
            "display_datetime_tz":"utc"
        }}]});
        let widgets: Vec<Widget> = player_widgets(&styled).collect();
        assert_eq!(widgets[0].props["display_columns"], json!(["signout_time", "asset"]));
        assert_eq!(widgets[0].props["display_datetime_formats"]["signout_time"], "time_12");
        assert!(widgets[0].props["display_datetime_formats"].get("asset").is_none());
        assert_eq!(widgets[0].props["display_datetime_custom"]["signout_time"], "h:mm A");
        assert_eq!(widgets[0].props["display_datetime_tz"], "utc");
        assert!(widgets[0].props.get("display_table_id").is_none());
        let rejected = json!({"interactive":false,"widgets":[{"id":"table-1","widget_type":"data-table-display","x":0,"y":0,"w":50,"h":30,"z":0,"props":{
            "display_datetime_tz":"mars",
            "display_datetime_formats":{"signout_time":"javascript:alert(1)"},
            "display_datetime_custom":{"signout_time":"YYYY\nHH"}
        }}]});
        let widgets: Vec<Widget> = player_widgets(&rejected).collect();
        assert!(widgets[0].props.get("display_datetime_tz").is_none());
        assert!(widgets[0].props.get("display_datetime_formats").is_none());
        assert!(widgets[0].props.get("display_datetime_custom").is_none());
    }

    #[test]
    fn editable_columns_default_to_displayed_columns_when_unset_or_empty() {
        let displayed = vec!["name".into(), "department".into()];
        assert_eq!(resolve_editable_columns(&json!({}), &displayed), displayed);
        assert_eq!(resolve_editable_columns(&json!({"display_editable_columns": []}), &displayed), displayed);
        assert_eq!(
            resolve_editable_columns(&json!({"display_editable_columns": ["department", "secret"]}), &displayed),
            vec!["department".to_string()]
        );
    }

    #[test]
    fn required_columns_default_to_none_and_only_apply_to_editable_columns() {
        let editable = vec!["name".into(), "department".into()];
        assert!(resolve_required_columns(&json!({}), &editable).is_empty());
        assert!(resolve_required_columns(&json!({"display_required_columns": []}), &editable).is_empty());
        assert_eq!(
            resolve_required_columns(&json!({"display_required_columns": ["department", "secret"]}), &editable),
            vec!["department".to_string()]
        );
        let cfg = DisplayConfig {
            display_table_id: "table-1".into(),
            display_columns: vec!["name".into(), "ok".into()],
            display_filter_key: String::new(),
            display_filter_op: FilterOp::Equals,
            display_filter_value: String::new(),
            display_filter_invert: false,
        };
        let name: FieldSpec = serde_json::from_value(json!({
            "id":"field-1","key":"name","label":"Name","type":"text","required":false,"config":{},"pii":false
        })).unwrap();
        let flag: FieldSpec = serde_json::from_value(json!({
            "id":"field-2","key":"ok","label":"OK","type":"bool","required":false,"config":{},"pii":false
        })).unwrap();
        let allowed = vec!["name".to_string(), "ok".to_string()];
        let required = vec!["name".to_string(), "ok".to_string()];
        let blank = BTreeMap::from([("name".to_owned(), json!("  "))]);
        assert!(matches!(validate_edit_values(&cfg, &[name.clone(), flag.clone()], &blank, &allowed, true, &required), Err(OpError::Invalid(_))));
        let filled = BTreeMap::from([("name".to_owned(), json!("Ada"))]);
        assert_eq!(validate_edit_values(&cfg, &[name.clone(), flag.clone()], &filled, &allowed, true, &required).unwrap(), json!({"name":"Ada"}));
        let no = BTreeMap::from([("ok".to_owned(), json!(false))]);
        assert_eq!(validate_edit_values(&cfg, &[name, flag], &no, &allowed, true, &required).unwrap(), json!({"ok":false}));
    }

    #[tokio::test]
    async fn widget_required_column_blocks_blank_edit_and_writes_nothing() {
        use crate::interactive_data::{create_table, FieldInput, NewTable};
        let repo = crate::test_db::repo().await;
        let (table, fields) = create_table(&repo, NewTable {
            name: "Required column fixture", description: None,
            fields: vec![
                FieldInput { label: Some("Name".into()), field_type: Some("text".into()), required: Some(false), key: Some("name".into()), ..Default::default() },
                FieldInput { label: Some("Note".into()), field_type: Some("text".into()), required: Some(false), key: Some("note".into()), ..Default::default() },
            ],
            source: "test", template_id: None, pii_level: None, slug: None, id: None,
            kind: "submissions", key_field: None,
        }, None).await.unwrap();
        let cfg = DisplayConfig {
            display_table_id: table.id.clone(),
            display_columns: vec!["name".into(), "note".into()],
            display_filter_key: String::new(),
            display_filter_op: FilterOp::Equals,
            display_filter_value: String::new(),
            display_filter_invert: false,
        };
        let at = now();
        let id = uuid::Uuid::new_v4().to_string();
        let values = serde_json::to_string(&BTreeMap::from([
            ("name".to_string(), json!("Ada")), ("note".to_string(), json!("Hello")),
        ])).unwrap();
        crate::interactive_data::x(&repo, "INSERT INTO data_records (id,table_id,schema_version,values_json,collected_at,received_at,source,verified) VALUES (?1,?2,1,?3,?4,?4,'player',1)", &[
            DVal::t(&id), DVal::t(&table.id), DVal::t(values), DVal::t(&at),
        ]).await.unwrap();
        let blank = PlayerEditPayload {
            record_id: id.clone(), expected_received_at: at.clone(),
            values: BTreeMap::from([("name".to_string(), json!("  "))]),
        };
        let required = vec!["name".to_string()];
        assert!(matches!(apply_player_edit(&repo, &cfg, &fields, &blank, "player-new", &cfg.display_columns, &required).await, Err(OpError::Invalid(_))));
        let saved = q(&repo, "SELECT values_json FROM data_records WHERE id = ?1", &[DVal::t(&id)]).await.unwrap();
        let saved_values: Value = serde_json::from_str(&saved[0][0].s()).unwrap();
        assert_eq!(saved_values["name"], "Ada");
        let filled = PlayerEditPayload {
            record_id: id.clone(), expected_received_at: at.clone(),
            values: BTreeMap::from([("name".to_string(), json!("Bea"))]),
        };
        apply_player_edit(&repo, &cfg, &fields, &filled, "player-new", &cfg.display_columns, &required).await.unwrap();
        let after = q(&repo, "SELECT values_json FROM data_records WHERE id = ?1", &[DVal::t(&id)]).await.unwrap();
        let after_values: Value = serde_json::from_str(&after[0][0].s()).unwrap();
        assert_eq!(after_values["name"], "Bea");
        let optional_blank = PlayerEditPayload {
            record_id: id.clone(),
            expected_received_at: q(&repo, "SELECT received_at FROM data_records WHERE id = ?1", &[DVal::t(&id)]).await.unwrap()[0][0].s(),
            values: BTreeMap::from([("note".to_string(), json!(""))]),
        };
        apply_player_edit(&repo, &cfg, &fields, &optional_blank, "player-new", &cfg.display_columns, &required).await.unwrap();
    }

    #[test]
    fn only_displayed_safe_fields_are_accepted_for_row_edits() {
        let cfg = DisplayConfig {
            display_table_id: "table-1".into(),
            display_columns: vec!["name".into()],
            display_filter_key: "department".into(),
            display_filter_op: FilterOp::Equals,
            display_filter_value: "Science".into(),
            display_filter_invert: false,
        };
        let field: FieldSpec = serde_json::from_value(json!({
            "id":"field-1","key":"name","label":"Name","type":"text","required":true,"config":{},"pii":false
        })).unwrap();
        let good = BTreeMap::from([("name".to_owned(), json!("  Alice  "))]);
        let allowed = vec!["name".to_string()];
        assert_eq!(validate_edit_values(&cfg, std::slice::from_ref(&field), &good, &allowed, true, &[]).unwrap(), json!({"name":"Alice"}));
        let hidden = BTreeMap::from([("secret".to_owned(), json!("value"))]);
        assert!(matches!(validate_edit_values(&cfg, std::slice::from_ref(&field), &hidden, &allowed, true, &[]), Err(OpError::Forbidden(_))));
        let blank = BTreeMap::from([("name".to_owned(), json!("  "))]);
        assert!(matches!(validate_edit_values(&cfg, std::slice::from_ref(&field), &blank, &allowed, true, &[]), Err(OpError::Invalid(_))));
        assert!(matches!(validate_edit_values(&cfg, std::slice::from_ref(&field), &good, &allowed, false, &[]), Err(OpError::Forbidden(_))));
        let locked = BTreeMap::from([("name".to_owned(), json!("Alice"))]);
        assert!(matches!(validate_edit_values(&cfg, &[field], &locked, &[], true, &[]), Err(OpError::Forbidden(_))));
    }

    #[test]
    fn only_published_interactive_editable_widget_can_enable_row_edits() {
        assert!(widget_is_editable(&layout(true, true), "table-1"));
        assert!(!widget_is_editable(&layout(false, true), "table-1"));
        assert!(!widget_is_editable(&layout(true, false), "table-1"));
        assert!(!widget_is_editable(&layout(true, true), "other-widget"));
        let display_only: Layout = serde_json::from_value(json!({
            "id": "layout-1", "name": "Test", "interactive": true,
            "widgets": [{"id":"table-1", "widget_type":"data-table-display", "x":0,"y":0,"w":50,"h":30,"z":0,"props":{"editable":true,"display_only":true}}]
        })).unwrap();
        assert!(!widget_is_editable(&display_only, "table-1"));
    }

    #[test]
    fn filled_filter_allows_a_blank_value_and_equals_still_needs_one() {
        let filled = config(&json!({
            "display_table_id": "table-1", "display_columns": ["name"],
            "display_filter_key": "signed_out", "display_filter_op": "filled", "display_filter_value": "",
            "display_filter_invert": true
        })).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(filled.display_filter_op, FilterOp::Filled);
        assert!(filled.display_filter_value.is_empty());
        assert!(filled.display_filter_invert);
        let empty = config(&json!({
            "display_table_id": "table-1", "display_columns": ["name"],
            "display_filter_key": "status", "display_filter_op": "empty", "display_filter_value": "",
            "display_filter_invert": true
        })).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(empty.display_filter_op, FilterOp::Empty);
        assert!(empty.display_filter_value.is_empty());
        assert!(empty.display_filter_invert);
        assert!(config(&json!({
            "display_table_id": "table-1", "display_columns": ["name"],
            "display_filter_key": "status", "display_filter_op": "equals", "display_filter_value": ""
        })).is_err());
        let unfiltered = config(&json!({
            "display_table_id": "table-1", "display_columns": ["name"],
            "display_filter_key": "", "display_filter_op": "equals", "display_filter_value": ""
        })).unwrap_or_else(|error| panic!("{error}"));
        assert!(unfiltered.display_filter_key.is_empty());
    }

    #[tokio::test]
    async fn display_filter_invert_filled_and_bool_yes_no_on_read_and_edit() {
        use crate::interactive_data::{create_table, load_fields, FieldInput, NewTable};
        let repo = crate::test_db::repo().await;
        let (table, _fields) = create_table(&repo, NewTable {
            name: "Display filter fixture", description: None,
            fields: vec![
                FieldInput { label: Some("Name".into()), field_type: Some("text".into()), required: Some(true), key: Some("name".into()), ..Default::default() },
                FieldInput { label: Some("Status".into()), field_type: Some("text".into()), key: Some("status".into()), ..Default::default() },
                FieldInput { label: Some("Signed out".into()), field_type: Some("bool".into()), key: Some("signed_out".into()), ..Default::default() },
            ],
            source: "test", template_id: None, pii_level: None, slug: None, id: None,
            kind: "directory", key_field: None,
        }, None).await.unwrap();
        let insert = |name: &str, status: Option<&str>, signed: Option<bool>| {
            let mut values = BTreeMap::new();
            values.insert("name".to_string(), json!(name));
            if let Some(status) = status { values.insert("status".to_string(), json!(status)); }
            if let Some(signed) = signed { values.insert("signed_out".to_string(), json!(signed)); }
            (uuid::Uuid::new_v4().to_string(), serde_json::to_string(&values).unwrap(), now())
        };
        let rows = [
            insert("Ada", Some("Repair"), Some(true)),
            insert("Bea", Some("Ready"), Some(false)),
            insert("Cara", None, None),
            insert("Dee", Some("  repair "), None),
        ];
        for (id, values, at) in &rows {
            crate::interactive_data::x(&repo, "INSERT INTO data_records (id,table_id,schema_version,values_json,collected_at,received_at,source,verified) VALUES (?1,?2,1,?3,?4,?4,'player',1)", &[
                DVal::t(id), DVal::t(&table.id), DVal::t(values), DVal::t(at),
            ]).await.unwrap();
        }
        let layout_for = |cfg: &DisplayConfig| -> Layout {
            serde_json::from_value(json!({
                "id": "layout-1", "name": "Display", "interactive": true,
                "widgets": [{"id":"table-1","widget_type":"data-table-display","x":0,"y":0,"w":50,"h":30,"z":0,"props":{
                    "editable": true,
                    "display_table_id": cfg.display_table_id,
                    "display_columns": cfg.display_columns,
                    "display_filter_key": cfg.display_filter_key,
                    "display_filter_op": cfg.display_filter_op.as_str(),
                    "display_filter_value": cfg.display_filter_value,
                    "display_filter_invert": cfg.display_filter_invert
                }}]
            })).unwrap()
        };
        let names = |payload: &Value| {
            let mut out: Vec<String> = payload["rows"].as_array().unwrap().iter().filter_map(|row| row[0].as_str().map(str::to_string)).collect();
            out.sort();
            out
        };
        let yes = DisplayConfig {
            display_table_id: table.id.clone(),
            display_columns: vec!["name".into(), "status".into(), "signed_out".into()],
            display_filter_key: "signed_out".into(),
            display_filter_op: FilterOp::Equals,
            display_filter_value: "Yes".into(),
            display_filter_invert: false,
        };
        let shown = read(&repo, &layout_for(&yes), "table-1").await.unwrap_or_else(|error| panic!("{error}")).0;
        assert_eq!(names(&shown), vec!["Ada"]);
        let hide_yes = DisplayConfig { display_filter_invert: true, ..yes.clone() };
        let hidden = read(&repo, &layout_for(&hide_yes), "table-1").await.unwrap_or_else(|error| panic!("{error}")).0;
        assert_eq!(names(&hidden), vec!["Bea", "Cara", "Dee"]);
        let no = DisplayConfig { display_filter_value: "No".into(), ..yes.clone() };
        let no_rows = read(&repo, &layout_for(&no), "table-1").await.unwrap_or_else(|error| panic!("{error}")).0;
        assert_eq!(names(&no_rows), vec!["Bea"], "False (No) matches boolean false and not blank");
        let hide_no = DisplayConfig { display_filter_invert: true, ..no.clone() };
        let hide_no_rows = read(&repo, &layout_for(&hide_no), "table-1").await.unwrap_or_else(|error| panic!("{error}")).0;
        assert_eq!(names(&hide_no_rows), vec!["Ada", "Cara", "Dee"]);
        let none_bool = DisplayConfig {
            display_filter_op: FilterOp::Empty,
            display_filter_value: String::new(),
            ..yes.clone()
        };
        let none_bool_rows = read(&repo, &layout_for(&none_bool), "table-1").await.unwrap_or_else(|error| panic!("{error}")).0;
        assert_eq!(names(&none_bool_rows), vec!["Cara", "Dee"], "None on Yes/No matches unset, not False");
        let not_none_bool = DisplayConfig { display_filter_invert: true, ..none_bool.clone() };
        let not_none_bool_rows = read(&repo, &layout_for(&not_none_bool), "table-1").await.unwrap_or_else(|error| panic!("{error}")).0;
        assert_eq!(names(&not_none_bool_rows), vec!["Ada", "Bea"]);
        let none_text = DisplayConfig {
            display_table_id: table.id.clone(),
            display_columns: vec!["name".into()],
            display_filter_key: "status".into(),
            display_filter_op: FilterOp::Empty,
            display_filter_value: String::new(),
            display_filter_invert: false,
        };
        let none_text_rows = read(&repo, &layout_for(&none_text), "table-1").await.unwrap_or_else(|error| panic!("{error}")).0;
        assert_eq!(names(&none_text_rows), vec!["Cara"]);
        let filled = DisplayConfig {
            display_table_id: table.id.clone(),
            display_columns: vec!["name".into()],
            display_filter_key: "status".into(),
            display_filter_op: FilterOp::Filled,
            display_filter_value: String::new(),
            display_filter_invert: true,
        };
        let blanks = read(&repo, &layout_for(&filled), "table-1").await.unwrap_or_else(|error| panic!("{error}")).0;
        assert_eq!(names(&blanks), vec!["Cara"]);

        let fields = load_fields(&repo, &table.id).await.unwrap();
        let bea = rows.iter().find(|(_, values, _)| values.contains("Bea")).unwrap();
        let payload = PlayerEditPayload {
            record_id: bea.0.clone(), expected_received_at: bea.2.clone(),
            values: BTreeMap::from([("name".into(), json!("Bea edited"))]),
        };
        apply_player_edit(&repo, &hide_yes, &fields, &payload, "player-new", &hide_yes.display_columns, &[]).await.unwrap();
        let ada = rows.iter().find(|(_, values, _)| values.contains("Ada")).unwrap();
        let blocked = PlayerEditPayload {
            record_id: ada.0.clone(), expected_received_at: ada.2.clone(),
            values: BTreeMap::from([("name".into(), json!("Ada blocked"))]),
        };
        assert!(matches!(apply_player_edit(&repo, &hide_yes, &fields, &blocked, "player-next", &hide_yes.display_columns, &[]).await, Err(OpError::Conflict(_))));
        let cara = rows.iter().find(|(_, values, _)| values.contains("Cara")).unwrap();
        let blank_edit = PlayerEditPayload {
            record_id: cara.0.clone(), expected_received_at: cara.2.clone(),
            values: BTreeMap::from([("name".into(), json!("Cara edited"))]),
        };
        apply_player_edit(&repo, &filled, &fields, &blank_edit, "player-blank", &["name".into()], &[]).await.unwrap();
        let dee = rows.iter().find(|(_, values, _)| values.contains("Dee")).unwrap();
        let filled_block = PlayerEditPayload {
            record_id: dee.0.clone(), expected_received_at: dee.2.clone(),
            values: BTreeMap::from([("name".into(), json!("Dee blocked"))]),
        };
        assert!(matches!(apply_player_edit(&repo, &filled, &fields, &filled_block, "player-next", &["name".into()], &[]).await, Err(OpError::Conflict(_))));
    }
}

fn display_cell(value: &Value) -> String {
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Number(_) | Value::Bool(_) => value.to_string(),
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
        _ => String::new(),
    };
    text.chars().take(256).collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlayerEditPayload {
    record_id: String,
    expected_received_at: String,
    values: BTreeMap<String, Value>,
}

fn validate_edit_values(cfg: &DisplayConfig, fields: &[FieldSpec], values: &BTreeMap<String, Value>, editable_columns: &[String], widget_editable: bool, required_columns: &[String]) -> Result<Value, OpError> {
    if !widget_editable {
        return Err(OpError::Forbidden("This Data-table is not editable on this layout".into()));
    }
    if values.is_empty() || values.len() > MAX_COLUMNS {
        return Err(OpError::Invalid("Provide at least one displayed field to save".into()));
    }
    let mut patch = serde_json::Map::new();
    let mut missing = Vec::new();
    for (key, raw) in values {
        if !cfg.display_columns.iter().any(|shown| shown == key) {
            return Err(OpError::Forbidden("Only displayed fields can be edited".into()));
        }
        if !editable_columns.iter().any(|allowed| allowed == key) {
            return Err(OpError::Forbidden("This column is locked and cannot be edited on the kiosk".into()));
        }
        let field = fields.iter().find(|field| field.key == *key && safe_column(field))
            .ok_or_else(|| OpError::Forbidden("Only displayed fields can be edited".into()))?;
        let value = validate_value(field, raw).map_err(OpError::Invalid)?;
        let widget_required = required_columns.iter().any(|required| required == key);
        if (field.required || widget_required) && widget_required_blank(field, &value) {
            missing.push(field.label.clone());
            continue;
        }
        patch.insert(key.clone(), value);
    }
    if !missing.is_empty() {
        return Err(OpError::Invalid(format!("Required: {}", missing.join(", "))));
    }
    Ok(Value::Object(patch))
}

async fn apply_player_edit(
    repo: &ClientRepository,
    cfg: &DisplayConfig,
    fields: &[FieldSpec],
    payload: &PlayerEditPayload,
    client_id: &str,
    editable_columns: &[String],
    required_columns: &[String],
) -> Result<String, OpError> {
    let patch = validate_edit_values(cfg, fields, &payload.values, editable_columns, true, required_columns)?;
    let patch_text = serde_json::to_string(&patch).map_err(|error| OpError::Internal(format!("serialize Data-table edit: {error}")))?;
    let before_rows = q(repo, "SELECT values_json FROM data_records WHERE id = ?1 AND table_id = ?2 AND deleted_at IS NULL", &[DVal::t(&payload.record_id), DVal::t(&cfg.display_table_id)]).await.map_err(OpError::Internal)?;
    let before: serde_json::Map<String, Value> = before_rows.first().and_then(|row| row[0].text()).and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
    let detail = json!({"fields": payload.values.keys().collect::<Vec<_>>()});
    let detail_text = serde_json::to_string(&detail).map_err(|error| OpError::Internal(format!("serialize Data-table edit audit: {error}")))?;
    let predicate = row_filter::sql_predicate(row_filter::values_json_doc(), 8, 9, 11, 12);
    let sql = format!("WITH changed AS (UPDATE data_records SET values_json = ((CASE WHEN left(ltrim(values_json), 1) = '{{' THEN values_json::jsonb ELSE '{{}}'::jsonb END) || ?4::text::jsonb)::text, received_at = ?5::text, client_id = ?6::text WHERE id = ?1::text AND table_id = ?2::text AND received_at::text = ?3::text AND deleted_at IS NULL AND (?8::text = '' OR {predicate}) RETURNING id) INSERT INTO data_audit (id, at, actor, action, table_id, target, detail_json) SELECT ?7::text, ?5::text, ?6::text, 'record.display_update', ?2::text, id, ?10::text FROM changed RETURNING target");
    let updated_at = now();
    let result = q(repo, &sql, &[
        DVal::t(&payload.record_id), DVal::t(&cfg.display_table_id), DVal::t(&payload.expected_received_at),
        DVal::t(patch_text), DVal::t(updated_at.clone()), DVal::t(client_id), DVal::t(uuid::Uuid::new_v4().to_string()),
        DVal::t(&cfg.display_filter_key), DVal::t(&cfg.display_filter_value), DVal::t(detail_text),
        DVal::t(cfg.display_filter_op.as_str()), DVal::t(row_filter::invert_flag(cfg.display_filter_invert)),
    ]).await.map_err(OpError::Internal)?;
    if result.is_empty() {
        return Err(OpError::Conflict("This row changed or no longer matches the table filter. Refresh and try again.".into()));
    }
    if let Ok(Some(table)) = load_table(repo, &cfg.display_table_id).await {
        let after_rows = q(repo, "SELECT values_json FROM data_records WHERE id = ?1", &[DVal::t(&payload.record_id)]).await.unwrap_or_default();
        let after: serde_json::Map<String, Value> = after_rows.first().and_then(|row| row[0].text()).and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        let touched: Vec<String> = payload.values.keys().cloned().collect();
        crate::interactive_data::reporting::capture_update_best_effort(
            repo, &table, fields, &payload.record_id, None, "display", &before, &after, Some(&touched),
        ).await;
    }
    crate::show_on_trigger::notify_table_changed(repo, &cfg.display_table_id).await;
    Ok(updated_at)
}

fn player_query_valid(request: &PlayerQuery) -> bool {
    request.display.valid() && !request.client_id.is_empty() && request.client_id.len() <= 128
        && !request.client_id.chars().any(char::is_control)
}

pub(crate) async fn player_update(
    State(repo): State<ClientRepository>, Extension(auth): Extension<AuthState>, headers: HeaderMap,
    Query(request): Query<PlayerQuery>, Json(payload): Json<PlayerEditPayload>,
) -> Result<Json<Value>, axum::response::Response> {
    let fail = |code, message: &str| (code, message.to_owned()).into_response();
    validate_client_display_index(request.display_index).map_err(IntoResponse::into_response)?;
    require_client_or_admin_or_player(&repo, &auth, &request.client_id, Some(request.display_index), &headers)
        .await.map_err(IntoResponse::into_response)?;
    if !player_query_valid(&request) || payload.record_id.is_empty() || payload.record_id.len() > 128
        || payload.record_id.chars().any(char::is_control) || payload.expected_received_at.is_empty()
        || payload.expected_received_at.len() > 128 || payload.expected_received_at.chars().any(char::is_control)
    {
        return Err(fail(StatusCode::BAD_REQUEST, "Invalid Data-table edit request"));
    }
    match crate::interactive_data::access::display_allows_layout(&repo, &request.client_id, request.display_index, &request.display.layout_id).await {
        Ok(true) => {}
        Ok(false) => return Err(fail(StatusCode::FORBIDDEN, "Layout is not assigned to this display")),
        Err(error) => {
            log::error!("data table edit assignment: {error}");
            return Err(fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"));
        }
    }
    let layout = repo.get_published_layout(&request.display.layout_id).await
        .map_err(|error| { log::error!("data table edit published layout: {error}"); fail(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error") })?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "Published layout not found"))?;
    if !widget_is_editable(&layout, &request.display.widget) {
        return Err(fail(StatusCode::FORBIDDEN, "This Data-table is not editable on this layout"));
    }
    let widget = layout.widgets.iter().find(|widget| widget.id == request.display.widget)
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "Data-table widget not found"))?;
    let (cfg, _) = resolve(&repo, &widget.props).await.map_err(|error| error.into_response())?;
    let table = load_table(&repo, &cfg.display_table_id).await.map_err(|error| error.into_response())?
        .filter(|table| table.archived_at.is_none())
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "Data-table is unavailable"))?;
    let fields = load_fields(&repo, &table.id).await.map_err(|error| error.into_response())?;
    let editable_columns = resolve_editable_columns(&widget.props, &cfg.display_columns);
    let required_columns = resolve_required_columns(&widget.props, &editable_columns);
    let updated_at = apply_player_edit(&repo, &cfg, &fields, &payload, &request.client_id, &editable_columns, &required_columns)
        .await.map_err(IntoResponse::into_response)?;
    Ok(Json(json!({"ok":true,"record_id":payload.record_id,"received_at":updated_at})))
}

#[derive(Deserialize)]
pub(crate) struct DisplayQuery { layout_id: String, widget: String }
impl DisplayQuery {
    fn valid(&self) -> bool {
        [&self.layout_id, &self.widget].iter().all(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
    }
}

pub(crate) async fn preview(
    State(repo): State<ClientRepository>,
    Extension(_principal): Extension<AuthenticatedPrincipal>,
    Query(request): Query<DisplayQuery>,
) -> Result<impl IntoResponse, OpError> {
    if !request.valid() { return Err(OpError::Invalid("Invalid display request".into())); }
    let layout = repo.get_layout(&request.layout_id).await?.ok_or_else(|| OpError::NotFound("Layout not found".into()))?;
    Ok(([(header::CACHE_CONTROL, "no-store")], read(&repo, &layout, &request.widget).await?))
}

#[derive(Deserialize)]
pub(crate) struct PlayerQuery {
    client_id: String,
    display_index: i64,
    #[serde(flatten)]
    display: DisplayQuery,
}

pub(crate) async fn player(
    State(repo): State<ClientRepository>, Extension(auth): Extension<AuthState>, headers: HeaderMap,
    Query(request): Query<PlayerQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let forbidden = || (StatusCode::FORBIDDEN, "Layout is not assigned to this display".to_owned());
    let internal = |e: String| { log::error!("data display assignment: {e}"); (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_owned()) };
    validate_client_display_index(request.display_index)?;
    require_client_or_admin_or_player(&repo, &auth, &request.client_id, Some(request.display_index), &headers).await?;
    if !request.display.valid() { return Err((StatusCode::BAD_REQUEST, "Invalid display request".into())); }
    match crate::interactive_data::access::display_allows_layout(&repo, &request.client_id, request.display_index, &request.display.layout_id).await {
        Ok(true) => {}
        Ok(false) => return Err(forbidden()),
        Err(error) => return Err(internal(error)),
    }
    let layout = repo.get_published_layout(&request.display.layout_id).await.map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "Published layout not found".into()))?;
    let response = match read(&repo, &layout, &request.display.widget).await {
        Ok(body) => ([(header::CACHE_CONTROL, "no-store")], body).into_response(),
        Err(error) => error.into_response(),
    };
    Ok(response)
}
