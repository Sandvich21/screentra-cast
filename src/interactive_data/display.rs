//! Read-only, filtered Data-table display. Player requests never supply a table,
//! columns, or predicate: only the latest published layout supplies those.
use super::{load_fields, load_table, q, valid_key, DVal, FieldSpec, OpError};
use crate::{
    api::{require_client_or_admin_or_player, validate_client_display_index, ClientRepository},
    auth::AuthState,
    middleware::{role_has_capability, AuthenticatedPrincipal},
    models::{Layout, Widget, WidgetType},
};
use axum::{extract::{Query, State}, http::{header, HeaderMap, StatusCode}, response::IntoResponse, Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

const MAX_COLUMNS: usize = 12;
const MAX_ROWS: i64 = 25;

#[derive(Deserialize)]
struct DisplayConfig {
    display_table_id: String,
    display_columns: Vec<String>,
    display_filter_key: String,
    display_filter_op: FilterOp,
    display_filter_value: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FilterOp { Equals, Contains }

fn safe_column(field: &FieldSpec) -> bool {
    field.visible() && !field.pii && !matches!(field.field_type.as_str(), "email" | "phone" | "directory_person")
}

fn config(props: &Value) -> Result<DisplayConfig, OpError> {
    let invalid = || OpError::Invalid("Data-table display needs a table, at least one display column, and a filter column, operator, and value".into());
    let mut cfg: DisplayConfig = serde_json::from_value(props.clone()).map_err(|_| invalid())?;
    cfg.display_filter_value = cfg.display_filter_value.trim().to_owned();
    if cfg.display_table_id.is_empty() || cfg.display_table_id.len() > 128
        || cfg.display_columns.is_empty() || cfg.display_columns.len() > MAX_COLUMNS
        || !cfg.display_columns.iter().all(|key| valid_key(key))
        || cfg.display_columns.iter().collect::<HashSet<_>>().len() != cfg.display_columns.len()
        || !valid_key(&cfg.display_filter_key) || cfg.display_filter_value.is_empty()
        || cfg.display_filter_value.chars().count() > 200 || cfg.display_filter_value.chars().any(char::is_control)
    {
        return Err(invalid());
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
    field(&cfg.display_filter_key)?;
    let labels = cfg.display_columns.iter().map(|key| field(key).map(|f| f.label.clone())).collect::<Result<Vec<_>, _>>()?;
    Ok((cfg, labels))
}

pub(crate) async fn validate_publish(repo: &ClientRepository, layout: &Layout, role: Option<&str>) -> Result<(), OpError> {
    for widget in layout.widgets.iter().filter(|w| w.widget_type == WidgetType::DataTableDisplay) {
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
        // The render endpoint only needs geometry and rotation. The server
        // keeps the source, columns and filter in the published snapshot.
        widget.props = json!({"rotation": widget.props["rotation"]});
        Some(widget)
    })
}

async fn read(repo: &ClientRepository, layout: &Layout, widget_id: &str) -> Result<Json<Value>, OpError> {
    let widget = layout.widgets.iter().find(|w| w.id == widget_id && w.widget_type == WidgetType::DataTableDisplay)
        .ok_or_else(|| OpError::NotFound("Data-table display widget not found".into()))?;
    let (cfg, columns) = resolve(repo, &widget.props).await?;
    let predicate = match cfg.display_filter_op {
        FilterOp::Equals => "lower(doc ->> ?2) = lower(?3)",
        FilterOp::Contains => "strpos(lower(doc ->> ?2), lower(?3)) > 0",
    };
    let sql = format!("SELECT (SELECT jsonb_object_agg(key, value)::text FROM jsonb_each(doc) WHERE key = ANY(string_to_array(?5, ','))) FROM (SELECT CASE WHEN left(ltrim(values_json), 1) = '{{' THEN values_json::jsonb ELSE '{{}}'::jsonb END AS doc, received_at, id FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL) records WHERE {predicate} ORDER BY received_at DESC, id DESC LIMIT ?4");
    let matches = q(repo, &sql, &[DVal::t(&cfg.display_table_id), DVal::t(&cfg.display_filter_key), DVal::t(&cfg.display_filter_value), DVal::i(MAX_ROWS), DVal::t(cfg.display_columns.join(","))]).await?;
    let rows: Vec<Vec<String>> = matches.iter().map(|row| {
        let values: Value = serde_json::from_str(&row[0].s()).unwrap_or(Value::Null);
        cfg.display_columns.iter().map(|key| display_cell(&values[key])).collect()
    }).collect();
    Ok(Json(json!({"columns": columns, "rows": rows})))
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
    let (assigned, _) = repo.get_display_config(&request.client_id, request.display_index).await.map_err(internal)?;
    let assigned = assigned.ok_or_else(forbidden)?;
    if assigned != request.display.layout_id {
        let sets = repo.get_layout_sets_for_layouts(std::slice::from_ref(&assigned)).await.map_err(internal)?;
        if !sets.get(&assigned).is_some_and(|set| set.items.iter().any(|item| item.layout_id == request.display.layout_id)) {
            return Err(forbidden());
        }
    }
    let layout = repo.get_published_layout(&request.display.layout_id).await.map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "Published layout not found".into()))?;
    let response = match read(&repo, &layout, &request.display.widget).await {
        Ok(body) => ([(header::CACHE_CONTROL, "no-store")], body).into_response(),
        Err(error) => error.into_response(),
    };
    Ok(response)
}
