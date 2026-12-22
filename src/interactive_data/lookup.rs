//! Field lookup: a display widget that reads one column from the row whose
//! match column equals a source widget's value. Player requests never supply a
//! table or column: only the published layout does.

use super::{load_fields, load_table, q, valid_key, DVal, FieldSpec, OpError};
use crate::{
    api::{require_client_or_admin_or_player, validate_client_display_index, ClientRepository},
    auth::AuthState,
    middleware::{role_has_capability, AuthenticatedPrincipal},
    models::{Layout, WidgetType},
};
use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

const MAX_QUERY: usize = 200;

#[derive(Clone, Debug)]
pub struct FieldLookupSpec {
    pub lookup_table_id: String,
    pub source_widget_id: String,
    pub match_key: String,
    pub display_key: String,
}

fn prop_str(props: &Value, key: &str) -> String {
    props.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string()
}

pub fn widget_kind(widget: &Value) -> Option<&str> {
    widget.get("widget_type").or_else(|| widget.get("type")).and_then(Value::as_str)
}

/// True when this widget should use the Field lookup runtime. Legacy
/// `checkin-lookup` widgets keep their original check-in mapping unless they
/// were reconfigured with Field lookup columns.
pub fn is_field_lookup_widget(kind: Option<&str>, props: &Value) -> bool {
    match kind {
        Some("field-lookup") => true,
        Some("checkin-lookup") => {
            !prop_str(props, "lookup_table_id").is_empty()
                || !prop_str(props, "match_key").is_empty()
                || !prop_str(props, "display_key").is_empty()
                || !prop_str(props, "source_widget_id").is_empty()
        }
        _ => false,
    }
}

pub fn is_legacy_checkin_widget(kind: Option<&str>, props: &Value) -> bool {
    kind == Some("checkin-lookup") && !is_field_lookup_widget(kind, props)
}

pub fn spec_from_props(props: &Value) -> Option<FieldLookupSpec> {
    let lookup_table_id = prop_str(props, "lookup_table_id");
    let match_key = prop_str(props, "match_key");
    let display_key = prop_str(props, "display_key");
    if lookup_table_id.is_empty() || !valid_key(&match_key) || !valid_key(&display_key) {
        return None;
    }
    if lookup_table_id.len() > 128 || lookup_table_id.chars().any(char::is_control) {
        return None;
    }
    let source_widget_id = {
        let source = prop_str(props, "source_widget_id");
        if source.is_empty() { prop_str(props, "scan_widget_id") } else { source }
    };
    Some(FieldLookupSpec { lookup_table_id, source_widget_id, match_key, display_key })
}

pub fn spec_from_widget(widget: &Value) -> Option<FieldLookupSpec> {
    let props = widget.get("props")?;
    if !is_field_lookup_widget(widget_kind(widget), props) {
        return None;
    }
    spec_from_props(props)
}

fn visible_field<'a>(fields: &'a [FieldSpec], key: &str) -> Option<&'a FieldSpec> {
    fields.iter().find(|field| field.key == key && field.visible())
}

fn display_cell(value: &Value) -> String {
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Number(_) | Value::Bool(_) => value.to_string(),
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
        Value::Object(map) => map.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
        _ => String::new(),
    };
    text.chars().take(256).collect()
}

pub async fn resolve(repo: &ClientRepository, spec: &FieldLookupSpec) -> Result<(), OpError> {
    let table = load_table(repo, &spec.lookup_table_id).await?
        .filter(|table| table.archived_at.is_none())
        .ok_or_else(|| OpError::Invalid("Field lookup needs an active table".into()))?;
    if table.pii_level == "sensitive" {
        return Err(OpError::Invalid("Sensitive tables cannot be shown in Field lookup".into()));
    }
    let fields = load_fields(repo, &table.id).await?;
    visible_field(&fields, &spec.match_key)
        .ok_or_else(|| OpError::Invalid("Field lookup match column must be a visible field".into()))?;
    visible_field(&fields, &spec.display_key)
        .ok_or_else(|| OpError::Invalid("Field lookup display column must be a visible field".into()))?;
    Ok(())
}

pub async fn lookup_field(repo: &ClientRepository, spec: &FieldLookupSpec, query: &str) -> Result<Value, String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(json!({"status": "empty"}));
    }
    if query.chars().count() > MAX_QUERY || query.chars().any(char::is_control) {
        return Ok(json!({"status": "not_found"}));
    }
    resolve(repo, spec).await.map_err(|error| error.to_string())?;
    let expr = "(CASE WHEN left(ltrim(values_json), 1) = '{' THEN values_json::jsonb ELSE '{}'::jsonb END ->> ?2)";
    let sql = format!(
        "SELECT values_json FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL AND lower(coalesce({expr}, '')) = lower(?3) ORDER BY collected_at DESC LIMIT 1"
    );
    let rows = q(repo, &sql, &[DVal::t(&spec.lookup_table_id), DVal::t(&spec.match_key), DVal::t(query)]).await?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(json!({"status": "not_found"}));
    };
    let values: Value = row[0].text().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or(Value::Null);
    let value = values.get(&spec.display_key).map(display_cell).unwrap_or_default();
    if value.is_empty() {
        return Ok(json!({"status": "not_found"}));
    }
    Ok(json!({"status": "found", "value": value}))
}

fn layout_widget<'a>(layout: &'a Layout, widget_id: &str) -> Option<&'a crate::models::Widget> {
    layout.widgets.iter().find(|widget| {
        widget.id == widget_id
            && matches!(widget.widget_type, WidgetType::FieldLookup | WidgetType::CheckinLookup)
    })
}

async fn read(repo: &ClientRepository, layout: &Layout, widget_id: &str, query: &str) -> Result<Json<Value>, OpError> {
    let widget = layout_widget(layout, widget_id)
        .ok_or_else(|| OpError::NotFound("Field lookup widget not found".into()))?;
    let widget_json = serde_json::to_value(widget).map_err(|error| OpError::Internal(error.to_string()))?;
    let Some(spec) = spec_from_widget(&widget_json) else {
        return Ok(Json(json!({"status": "empty"})));
    };
    lookup_field(repo, &spec, query).await.map(Json).map_err(OpError::Internal)
}

pub(crate) async fn validate_publish(repo: &ClientRepository, layout: &Layout, role: Option<&str>) -> Result<(), OpError> {
    for widget in &layout.widgets {
        let widget_json = serde_json::to_value(widget).unwrap_or(Value::Null);
        let Some(spec) = spec_from_widget(&widget_json) else { continue };
        if !role.is_some_and(|role| role_has_capability(role, "data_view")) {
            return Err(OpError::Forbidden("Publishing Field lookup requires permission to view data tables".into()));
        }
        resolve(repo, &spec).await?;
    }
    Ok(())
}

fn query_ok(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

#[derive(Deserialize)]
pub(crate) struct LookupQuery {
    layout_id: String,
    widget: String,
    #[serde(default)]
    q: String,
}

impl LookupQuery {
    fn valid(&self) -> bool {
        query_ok(&self.layout_id, 256) && query_ok(&self.widget, 256)
            && self.q.chars().count() <= MAX_QUERY && !self.q.chars().any(char::is_control)
    }
}

pub(crate) async fn preview(
    State(repo): State<ClientRepository>,
    Extension(_principal): Extension<AuthenticatedPrincipal>,
    Query(request): Query<LookupQuery>,
) -> Result<impl IntoResponse, OpError> {
    if !request.valid() {
        return Err(OpError::Invalid("Invalid field lookup request".into()));
    }
    let layout = repo.get_layout(&request.layout_id).await?.ok_or_else(|| OpError::NotFound("Layout not found".into()))?;
    Ok(([(header::CACHE_CONTROL, "no-store")], read(&repo, &layout, &request.widget, &request.q).await?))
}

#[derive(Deserialize)]
pub(crate) struct PlayerLookupQuery {
    client_id: String,
    display_index: i64,
    #[serde(flatten)]
    lookup: LookupQuery,
}

pub(crate) async fn player(
    State(repo): State<ClientRepository>,
    Extension(auth): Extension<AuthState>,
    headers: HeaderMap,
    Query(request): Query<PlayerLookupQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let forbidden = || (StatusCode::FORBIDDEN, "Layout is not assigned to this display".to_owned());
    let internal = |e: String| {
        log::error!("field lookup assignment: {e}");
        (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error".to_owned())
    };
    validate_client_display_index(request.display_index)?;
    require_client_or_admin_or_player(&repo, &auth, &request.client_id, Some(request.display_index), &headers).await?;
    if request.client_id.is_empty() || request.client_id.len() > 128 || request.client_id.chars().any(char::is_control) || !request.lookup.valid() {
        return Err((StatusCode::BAD_REQUEST, "Invalid field lookup request".into()));
    }
    let (assigned, _) = repo.get_display_config(&request.client_id, request.display_index).await.map_err(internal)?;
    let assigned = assigned.ok_or_else(forbidden)?;
    if assigned != request.lookup.layout_id {
        let sets = repo.get_layout_sets_for_layouts(std::slice::from_ref(&assigned)).await.map_err(internal)?;
        if !sets.get(&assigned).is_some_and(|set| set.items.iter().any(|item| item.layout_id == request.lookup.layout_id)) {
            return Err(forbidden());
        }
    }
    let layout = repo.get_published_layout(&request.lookup.layout_id).await.map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "Published layout not found".into()))?;
    let response = match read(&repo, &layout, &request.lookup.widget, &request.lookup.q).await {
        Ok(body) => ([(header::CACHE_CONTROL, "no-store")], body).into_response(),
        Err(error) => error.into_response(),
    };
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interactive_data::{create_table, x, FieldInput, NewTable};
    use serde_json::Map;

    #[test]
    fn field_lookup_spec_reads_new_props_and_legacy_scan_widget() {
        let widget = json!({
            "widget_type": "field-lookup",
            "props": {
                "lookup_table_id": "tbl",
                "scan_widget_id": "scan",
                "match_key": "laptop",
                "display_key": "name"
            }
        });
        let spec = spec_from_widget(&widget).unwrap();
        assert_eq!(spec.source_widget_id, "scan");
        assert_eq!(spec.match_key, "laptop");
        let alias = json!({
            "type": "checkin-lookup",
            "props": {
                "lookup_table_id": "tbl",
                "source_widget_id": "scan",
                "match_key": "laptop",
                "display_key": "name"
            }
        });
        assert!(spec_from_widget(&alias).is_some());
        let legacy = json!({
            "widget_type": "checkin-lookup",
            "props": {"open_table_id": "tbl", "device_key": "device", "scan_widget_id": "scan"}
        });
        assert!(spec_from_widget(&legacy).is_none());
        assert!(is_legacy_checkin_widget(Some("checkin-lookup"), &legacy["props"]));
    }

    #[test]
    fn scanner_input_and_field_lookup_round_trip() {
        let layout: crate::models::Layout = serde_json::from_value(json!({
            "id": "layout-1", "name": "Scan",
            "widgets": [
                {"id": "scan", "widget_type": "scanner-input", "x": 1.0, "y": 1.0, "w": 40.0, "h": 12.0, "z": 1, "props": {"label": "Laptop", "terminator": "both"}},
                {"id": "who", "widget_type": "field-lookup", "x": 1.0, "y": 20.0, "w": 40.0, "h": 16.0, "z": 2, "props": {"lookup_table_id": "tbl", "source_widget_id": "scan", "match_key": "laptop", "display_key": "name"}},
                {"id": "legacy", "widget_type": "checkin-lookup", "x": 1.0, "y": 40.0, "w": 40.0, "h": 16.0, "z": 3, "props": {"open_table_id": "tbl"}}
            ]
        })).unwrap();
        assert_eq!(layout.widgets[0].widget_type, WidgetType::ScannerInput);
        assert_eq!(layout.widgets[1].widget_type, WidgetType::FieldLookup);
        assert_eq!(layout.widgets[2].widget_type, WidgetType::CheckinLookup);
        let back = serde_json::to_value(&layout).unwrap();
        assert_eq!(back["widgets"][0]["widget_type"], "scanner-input");
        assert_eq!(back["widgets"][1]["widget_type"], "field-lookup");
        assert_eq!(back["widgets"][2]["widget_type"], "checkin-lookup");
    }

    #[tokio::test]
    async fn lookup_returns_the_display_column_from_the_matching_row() {
        let repo = crate::test_db::repo().await;
        let (table, _) = create_table(
            &repo,
            NewTable {
                name: "Laptop checkout",
                description: None,
                fields: vec![
                    FieldInput { label: Some("Laptop".into()), field_type: Some("text".into()), ..Default::default() },
                    FieldInput { label: Some("Name".into()), field_type: Some("text".into()), ..Default::default() },
                ],
                source: "test",
                template_id: None,
                pii_level: None,
                slug: None,
                id: None,
                kind: "submissions",
                key_field: None,
            },
            None,
        )
        .await
        .unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        let mut values = Map::new();
        values.insert("laptop".into(), json!("LT-14"));
        values.insert("name".into(), json!("Ada Lovelace"));
        x(&repo, "INSERT INTO data_records (id, table_id, schema_version, values_json, collected_at, received_at, source, verified) VALUES (?1, ?2, 1, ?3, ?4, ?4, 'player', 1)", &[
            DVal::t("row-1"), DVal::t(&table.id), DVal::t(Value::Object(values).to_string()), DVal::t(&now),
        ]).await.unwrap();
        let spec = FieldLookupSpec {
            lookup_table_id: table.id.clone(),
            source_widget_id: "scan".into(),
            match_key: "laptop".into(),
            display_key: "name".into(),
        };
        let hit = lookup_field(&repo, &spec, "lt-14").await.unwrap();
        assert_eq!(hit["status"], "found");
        assert_eq!(hit["value"], "Ada Lovelace");
        assert_eq!(lookup_field(&repo, &spec, "").await.unwrap()["status"], "empty");
        assert_eq!(lookup_field(&repo, &spec, "missing").await.unwrap()["status"], "not_found");
    }
}
