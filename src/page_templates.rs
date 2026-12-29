//! Layout page templates stored in `templates`, never in `layouts`.
//! Saving strips live data-table, field, print-trigger, e-sign, and directory
//! row links so a layout created from a template cannot write to an existing
//! table or fire an existing print trigger.

use crate::api::ClientRepository;
use crate::models::{Layout, Widget};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use serde_json::{json, Value};
use uuid::Uuid;

const LIVE_PROP_KEYS: &[&str] = &[
    "data_field_id",
    "dest_fields",
    "options_table_id",
    "options_value_key",
    "options_label_key",
    "options_filled_key",
    "open_table_id",
    "open_name_key",
    "lookup_table_id",
    "search_keys",
    "label_key",
    "display_keys",
    "fill_map",
    "lookup_filter_key",
    "lookup_filter_value",
    "directory_table_id",
    "device_key",
    "name_key",
    "device_name_key",
    "show_keys",
    "display_table_id",
    "display_columns",
    "display_filter_key",
    "display_filter_value",
    "match_key",
    "display_key",
];

pub fn router<S>() -> Router<S>
where
    ClientRepository: axum::extract::FromRef<S>,
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/templates/{id}/duplicate", post(duplicate_template))
        .route("/api/templates/{id}/create-layout", post(create_layout_from_template))
        .route("/api/layouts/{id}/save-as-template", post(save_layout_as_template))
        .route("/api/template-library", get(template_library))
}

pub fn strip_live_links(layout: &mut Layout) {
    layout.data_capture = None;
    layout.folder_id = None;
    if layout.kind == "label" {
        layout.kind = if layout.interactive { "interactive".into() } else { "signage".into() };
    }
    for widget in &mut layout.widgets {
        strip_widget_links(widget);
    }
}

fn strip_widget_links(widget: &mut Widget) {
    let Some(props) = widget.props.as_object_mut() else { return };
    for key in LIVE_PROP_KEYS {
        props.remove(*key);
    }
}

fn remap_widget_ids(layout: &mut Layout) {
    let mut map = std::collections::HashMap::new();
    for widget in &mut layout.widgets {
        let new_id = format!("w-{}", Uuid::new_v4());
        map.insert(widget.id.clone(), new_id.clone());
        widget.id = new_id;
    }
    for widget in &mut layout.widgets {
        let Some(props) = widget.props.as_object_mut() else { continue };
        for key in ["source_widget_id", "scan_widget_id"] {
            if let Some(old) = props.get(key).and_then(Value::as_str).map(str::to_string) {
                if let Some(new_id) = map.get(&old) {
                    props.insert(key.into(), json!(new_id));
                }
            }
        }
    }
}

fn err(code: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (code, Json(json!({"error": msg.into()})))
}

async fn load_page_template(repo: &ClientRepository, id: &str) -> Result<(crate::models::TemplateMeta, Layout), (StatusCode, Json<Value>)> {
    let meta = repo.get_template_meta(id).await.map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"))?
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "Template not found"))?;
    let json = repo.get_template(id).await.map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"))?
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "Template not found"))?;
    let mut value: Value = serde_json::from_str(&json).unwrap_or(json!({}));
    if let Some(obj) = value.as_object_mut() {
        obj.entry("id").or_insert(json!(id));
        obj.entry("name").or_insert(json!(meta.name.clone()));
        obj.entry("widgets").or_insert(json!([]));
        obj.entry("interactive").or_insert(json!(false));
        obj.entry("canvas_orientation").or_insert(json!("landscape"));
        obj.entry("page_type").or_insert(json!("single"));
        obj.entry("timing_mode").or_insert(json!("global"));
        obj.entry("duration").or_insert(json!(15));
    }
    let mut layout: Layout = serde_json::from_value(value).map_err(|_| err(StatusCode::BAD_REQUEST, "Template layout is invalid"))?;
    strip_live_links(&mut layout);
    Ok((meta, layout))
}

pub async fn patch_template(
    State(repo): State<ClientRepository>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (meta, mut layout) = load_page_template(&repo, &id).await?;
    if meta.is_builtin {
        return Err(err(StatusCode::FORBIDDEN, "Built-in templates cannot be changed"));
    }
    if let Some(name) = body.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        layout.name = name.to_string();
    }
    if let Some(incoming) = body.get("layout") {
        let mut value = incoming.clone();
        if let Some(obj) = value.as_object_mut() {
            obj.entry("id").or_insert(json!(id.clone()));
            obj.entry("name").or_insert(json!(layout.name.clone()));
            obj.entry("widgets").or_insert(json!([]));
        }
        layout = serde_json::from_value(value).map_err(|_| err(StatusCode::BAD_REQUEST, "Invalid layout"))?;
        if let Some(name) = body.get("name").and_then(Value::as_str) {
            layout.name = name.to_string();
        }
    }
    strip_live_links(&mut layout);
    crate::layout_normalize::normalize_layout(&mut layout);
    let stamp = Utc::now().to_rfc3339();
    let layout_json = serde_json::to_string(&layout).map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"))?;
    repo.save_page_template(&id, &layout.name, &meta.category, false, &layout_json, &stamp, "page")
        .await
        .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"))?;
    Ok(Json(json!({"id": id, "name": layout.name, "layout": layout})))
}

async fn duplicate_template(
    State(repo): State<ClientRepository>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (meta, mut layout) = load_page_template(&repo, &id).await?;
    remap_widget_ids(&mut layout);
    let new_id = Uuid::new_v4().to_string();
    layout.id = new_id.clone();
    layout.name = format!("{} copy", meta.name);
    let stamp = Utc::now().to_rfc3339();
    let layout_json = serde_json::to_string(&layout).map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"))?;
    repo.save_page_template(&new_id, &layout.name, "page_template", false, &layout_json, &stamp, "page")
        .await
        .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"))?;
    Ok(Json(json!({"id": new_id, "name": layout.name, "layout": layout})))
}

async fn create_layout_from_template(
    State(repo): State<ClientRepository>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Layout>, (StatusCode, Json<Value>)> {
    let (meta, mut layout) = load_page_template(&repo, &id).await?;
    strip_live_links(&mut layout);
    remap_widget_ids(&mut layout);
    let now = Utc::now().to_rfc3339();
    layout.id = Uuid::new_v4().to_string();
    layout.name = body.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&meta.name).to_string();
    layout.created_at = now.clone();
    layout.updated_at = now;
    layout.kind = if layout.interactive { "interactive".into() } else { "signage".into() };
    layout.data_capture = None;
    crate::layout_normalize::normalize_layout(&mut layout);
    repo.save_layout(&layout).await.map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"))?;
    // Intentionally do not copy layout_data_bindings, layout_field_bindings, or print_triggers.
    Ok(Json(layout))
}

async fn save_layout_as_template(
    State(repo): State<ClientRepository>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut layout = repo.get_layout(&id).await.map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"))?
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "Layout not found"))?;
    if layout.kind == "label" {
        return Err(err(StatusCode::BAD_REQUEST, "Label layouts are edited as label templates"));
    }
    strip_live_links(&mut layout);
    let name = body.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&layout.name).to_string();
    layout.name = name.clone();
    let template_id = Uuid::new_v4().to_string();
    layout.id = template_id.clone();
    let stamp = Utc::now().to_rfc3339();
    layout.created_at = stamp.clone();
    layout.updated_at = stamp.clone();
    let layout_json = serde_json::to_string(&layout).map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"))?;
    repo.save_page_template(&template_id, &name, "page_template", false, &layout_json, &stamp, "page")
        .await
        .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"))?;
    Ok(Json(json!({"id": template_id, "name": name, "layout": layout})))
}

async fn template_library(State(repo): State<ClientRepository>) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let pages = repo.list_templates().await.map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"))?;
    let widgets = repo.list_widget_presets(None).await.unwrap_or_default();
    let labels = crate::interactive_data::q(&repo, "SELECT t.layout_id, l.name, t.updated_at, t.size_id FROM label_templates t JOIN layouts l ON l.id = t.layout_id ORDER BY t.updated_at DESC", &[])
        .await
        .unwrap_or_default();
    let mut items = Vec::new();
    for preset in widgets {
        items.push(json!({"type":"widget","id": preset.id, "name": preset.name, "subtype": preset.widget_type, "updated_at": preset.updated_at}));
    }
    for page in pages {
        items.push(json!({"type":"page","id": page.id, "name": page.name, "subtype": page.category, "updated_at": if page.updated_at.is_empty() { page.created_at } else { page.updated_at }}));
    }
    for row in labels {
        items.push(json!({"type":"label","id": row[0].s(), "name": row[1].s(), "subtype": row[3].s(), "updated_at": row[2].s()}));
    }
    items.extend(crate::hall_pass::store::library_items(&repo).await);
    Ok(Json(json!({"templates": items})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interactive_data::{q, x, DVal};
    use crate::models::WidgetType;

    fn live_layout(id: &str) -> Layout {
        Layout {
            id: id.into(),
            name: "Visitor form".into(),
            widgets: vec![
                Widget { id: format!("{id}-name"), widget_type: WidgetType::Textbox, x: 8.0, y: 10.0, w: 40.0, h: 10.0, z: 1, props: json!({"label":"Name","required":true,"data_field_id":"field-name","dest_fields":{"data":"field-name","esign":"f.name"}}) },
                Widget { id: format!("{id}-drop"), widget_type: WidgetType::Dropdown, x: 8.0, y: 24.0, w: 40.0, h: 10.0, z: 2, props: json!({"label":"Laptop","options_from":"table","options_table_id":"table-live","options_value_key":"asset","options_label_key":"asset","data_field_id":"field-laptop"}) },
                Widget { id: format!("{id}-dir"), widget_type: WidgetType::DirectoryPerson, x: 8.0, y: 38.0, w: 40.0, h: 10.0, z: 3, props: json!({"label":"Who","required":true,"lookup_table_id":"dir-table","open_table_id":"signin-table","open_name_key":"name","match_key":"badge"}) },
            ],
            interactive: true,
            canvas_orientation: "landscape".into(),
            folder_id: None,
            page_type: "interactive".into(),
            timing_mode: "global".into(),
            duration: 15,
            shuffle: false,
            items: vec![],
            created_at: "2026-12-23T00:00:00Z".into(),
            updated_at: "2026-12-23T00:00:00Z".into(),
            data_capture: Some(json!({"table_id":"table-live"})),
            interactive_theme: Some(json!({"version":1,"preset":"dark"})),
            kind: "interactive".into(), publish_at: None, expires_at: None,
        }
    }

    #[test]
    fn strip_keeps_form_styling_and_clears_live_ids() {
        let mut layout = live_layout("src");
        strip_live_links(&mut layout);
        assert!(layout.data_capture.is_none());
        assert_eq!(layout.widgets[0].props["label"], "Name");
        assert_eq!(layout.widgets[0].props["required"], true);
        assert!(layout.widgets[0].props.get("data_field_id").is_none());
        assert!(layout.widgets[0].props.get("dest_fields").is_none());
        assert_eq!(layout.widgets[1].props["options_from"], "table");
        assert!(layout.widgets[1].props.get("options_table_id").is_none());
        assert!(layout.widgets[2].props.get("lookup_table_id").is_none());
        assert!(layout.widgets[2].props.get("open_table_id").is_none());
        assert!(layout.widgets[2].props.get("match_key").is_none());
        assert_eq!(layout.interactive_theme.as_ref().unwrap()["preset"], "dark");
    }

    #[tokio::test]
    async fn save_as_template_strips_bindings_and_print_triggers() {
        let repo = crate::test_db::repo().await;
        crate::printing::store::ensure_ready(&repo).await.expect("print catalog");
        let layout_id = format!("layout-{}", Uuid::new_v4());
        let layout = live_layout(&layout_id);
        repo.save_layout(&layout).await.expect("save layout");
        x(&repo, "INSERT INTO layout_data_bindings (layout_id, binding_json, updated_at) VALUES (?1, ?2, ?3)", &[
            DVal::t(&layout_id),
            DVal::t(json!({"table_id":"table-live","esign":{"form_id":"form-1"},"destinations":["data","esign"]}).to_string()),
            DVal::t("2026-12-23T00:00:00Z"),
        ]).await.expect("binding");
        x(&repo, "INSERT INTO layout_field_bindings (layout_id, widget_id, table_id, field_id) VALUES (?1,?2,?3,?4)", &[
            DVal::t(&layout_id), DVal::t(format!("{layout_id}-name")), DVal::t("table-live"), DVal::t("field-name"),
        ]).await.expect("field binding");
        let label_id = format!("label-{}", Uuid::new_v4());
        let mut label_layout = live_layout(&label_id);
        label_layout.kind = "label".into();
        label_layout.interactive = false;
        repo.save_layout(&label_layout).await.expect("label layout");
        x(&repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES (?1,NULL,'dk-1201',0,'fixed',true,'{}',?2,?2)", &[DVal::t(&label_id), DVal::t("2026-12-23T00:00:00Z")]).await.expect("label template");
        x(&repo, "INSERT INTO print_triggers (id, layout_id, template_id, event, target, copies, enabled, created_at, updated_at) VALUES (?1,?2,?3,'submit','same_client',1,true,?4,?4)", &[
            DVal::t(format!("trig-{layout_id}")), DVal::t(&layout_id), DVal::t(&label_id), DVal::t("2026-12-23T00:00:00Z"),
        ]).await.expect("print trigger");

        let saved = save_layout_as_template(State(repo.clone()), Path(layout_id.clone()), Json(json!({"name":"Visitor page"}))).await.expect("save as template").0;
        let template_id = saved["id"].as_str().unwrap().to_string();
        let stored = repo.get_template(&template_id).await.unwrap().unwrap();
        let snapshot: Layout = serde_json::from_str(&stored).unwrap();
        assert!(snapshot.data_capture.is_none());
        assert!(snapshot.widgets.iter().all(|w| w.props.get("data_field_id").is_none() && w.props.get("dest_fields").is_none() && w.props.get("options_table_id").is_none() && w.props.get("lookup_table_id").is_none()));
        assert_eq!(snapshot.widgets[0].props["label"], "Name");
        assert_eq!(snapshot.widgets[0].props["required"], true);

        let created = create_layout_from_template(State(repo.clone()), Path(template_id), Json(json!({}))).await.expect("create layout").0;
        assert_ne!(created.id, layout_id);
        assert!(created.data_capture.is_none());
        let bindings = q(&repo, "SELECT COUNT(*) FROM layout_field_bindings WHERE layout_id=?1", &[DVal::t(&created.id)]).await.unwrap();
        assert_eq!(bindings[0][0].int().unwrap_or(0), 0);
        let data_bindings = q(&repo, "SELECT COUNT(*) FROM layout_data_bindings WHERE layout_id=?1", &[DVal::t(&created.id)]).await.unwrap();
        assert_eq!(data_bindings[0][0].int().unwrap_or(0), 0);
        let triggers = q(&repo, "SELECT COUNT(*) FROM print_triggers WHERE layout_id=?1", &[DVal::t(&created.id)]).await.unwrap();
        assert_eq!(triggers[0][0].int().unwrap_or(0), 0);
        let listed = repo.list_layouts().await.unwrap();
        assert!(listed.iter().any(|item| item.id == created.id));
        assert!(!listed.iter().any(|item| item.id == saved["id"].as_str().unwrap()));
        // Original layout keeps its live links.
        let original_triggers = q(&repo, "SELECT COUNT(*) FROM print_triggers WHERE layout_id=?1", &[DVal::t(&layout_id)]).await.unwrap();
        assert_eq!(original_triggers[0][0].int().unwrap_or(0), 1);
    }
}
