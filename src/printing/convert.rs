//! Read-time conversion of legacy label templates onto shared element types.
//!
//! Older label makers stored data-table links in `label_bindings` and sometimes
//! used alias widget types (`border`, `divider`, `header`, …). Conversion copies
//! those links onto widget props, canonicalizes types, and leaves already-edited
//! props alone. The original JSON is kept on `options.legacy_label_snapshot` so
//! a later save can roll back. Conversion is idempotent.

use serde_json::{json, Map, Value};
use std::collections::HashMap;

pub const LABEL_ELEMENTS_VERSION: i64 = 3;

/// Map a stored label widget type (including aliases) onto a shared wire string.
pub fn canonical_label_type(raw: &str) -> &str {
    match raw {
        "border" | "box" | "frame" | "rect" => "rectangle",
        "divider" | "rule" | "separator" => "line",
        "header" | "title" | "spec" | "spec_line" | "character" | "character_line" | "field"
        | "label_text" => "text",
        "qrcode" | "qr_code" => "qr",
        "code128" | "code-128" => "barcode",
        "date" => "datetime",
        other => other,
    }
}

fn prop_str<'a>(props: &'a Value, key: &str) -> Option<&'a str> {
    props.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn props_already_bound(props: &Value) -> bool {
    matches!(prop_str(props, "source"), Some("field") | Some("builtin") | Some("record") | Some("column"))
        || prop_str(props, "field_id").is_some()
        || prop_str(props, "field_key").is_some()
        || prop_str(props, "builtin_key").is_some()
}

fn ensure_object(value: &mut Value) -> &mut Map<String, Value> {
    if !value.is_object() {
        *value = json!({});
    }
    value.as_object_mut().expect("object")
}

/// Copy a `label_bindings` row onto widget props when the props are not already bound.
fn apply_binding_to_props(props: &mut Value, binding: &Value, field_keys: &HashMap<String, String>) {
    if props_already_bound(props) {
        return;
    }
    let obj = ensure_object(props);
    let source = binding.get("source").and_then(Value::as_str).unwrap_or("field");
    obj.insert("source".into(), json!(source));
    if let Some(fid) = binding.get("field_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        obj.insert("field_id".into(), json!(fid));
        if let Some(key) = field_keys.get(fid) {
            obj.insert("field_key".into(), json!(key));
        }
    }
    if let Some(key) = binding.get("builtin_key").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        obj.insert("builtin_key".into(), json!(key));
    }
    if let Some(fmt) = binding.get("format").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        if obj.get("format").and_then(Value::as_str).unwrap_or("").is_empty() {
            obj.insert("format".into(), json!(fmt));
        }
    }
    if let Some(prefix) = binding.get("prefix").and_then(Value::as_str) {
        if obj.get("prefix").and_then(Value::as_str).unwrap_or("").is_empty() {
            obj.insert("prefix".into(), json!(prefix));
        }
    }
}

/// Convert a label template JSON document in place. Returns true when anything changed.
pub fn convert_legacy_label(template: &mut Value, field_keys: &HashMap<String, String>) -> bool {
    let mut changed = false;
    let bindings = template
        .get("bindings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let binding_by_id: HashMap<String, Value> = bindings
        .iter()
        .filter_map(|b| {
            b.get("widget_id")
                .and_then(Value::as_str)
                .map(|id| (id.to_string(), b.clone()))
        })
        .collect();

    if let Some(widgets) = template.get_mut("widgets").and_then(Value::as_array_mut) {
        for widget in widgets.iter_mut() {
            let raw_type = widget
                .get("widget_type")
                .or_else(|| widget.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("text")
                .to_string();
            if crate::line_shape::convert_widget(widget) {
                changed = true;
            }
            let raw_type = widget
                .get("widget_type")
                .or_else(|| widget.get("type"))
                .and_then(Value::as_str)
                .unwrap_or(raw_type.as_str())
                .to_string();
            let canonical = canonical_label_type(&raw_type).to_string();
            if canonical != raw_type {
                widget["widget_type"] = json!(canonical);
                changed = true;
            } else if widget.get("widget_type").and_then(Value::as_str) != Some(canonical.as_str()) {
                widget["widget_type"] = json!(canonical);
                changed = true;
            }
            let id = widget.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            if widget.get("props").is_none() {
                widget["props"] = json!({});
                changed = true;
            }
            if let Some(binding) = binding_by_id.get(&id) {
                let before = widget["props"].clone();
                apply_binding_to_props(&mut widget["props"], binding, field_keys);
                if widget["props"] != before {
                    changed = true;
                }
            }
            // Resolve a stored field_id to field_key when the table is known.
            if let Some(fid) = widget["props"].get("field_id").and_then(Value::as_str) {
                if widget["props"].get("field_key").and_then(Value::as_str).unwrap_or("").is_empty() {
                    if let Some(key) = field_keys.get(fid) {
                        widget["props"]["field_key"] = json!(key);
                        changed = true;
                    }
                }
            }
            if crate::code_symbol::convert_widget(widget) {
                changed = true;
            }
        }
    }

    let derived = bindings_from_widgets(template.get("widgets").unwrap_or(&json!([])));
    if template.get("bindings") != Some(&derived) {
        template["bindings"] = derived;
        changed = true;
    }

    let options = template.get("options").cloned().unwrap_or(json!({}));
    let mut options_obj = if options.is_object() { options } else { json!({}) };
    if options_obj.get("label_elements_version").and_then(Value::as_i64) != Some(LABEL_ELEMENTS_VERSION) {
        options_obj["label_elements_version"] = json!(LABEL_ELEMENTS_VERSION);
        changed = true;
    }
    template["options"] = options_obj;
    changed
}

/// Snapshot original widgets/bindings once, before the first converting save.
pub fn ensure_legacy_snapshot(template: &mut Value) {
    let options = template.get("options").cloned().unwrap_or(json!({}));
    let mut options_obj = if options.is_object() { options } else { json!({}) };
    if options_obj.get("legacy_label_snapshot").is_none() {
        options_obj["legacy_label_snapshot"] = json!({
            "widgets": template.get("widgets").cloned().unwrap_or(json!([])),
            "bindings": template.get("bindings").cloned().unwrap_or(json!([])),
        });
    }
    template["options"] = options_obj;
}

/// Restore widgets and bindings from the stored snapshot, if present.
pub fn rollback_legacy_snapshot(template: &mut Value) -> bool {
    let Some(snapshot) = template
        .get("options")
        .and_then(|o| o.get("legacy_label_snapshot"))
        .cloned()
    else {
        return false;
    };
    if let Some(widgets) = snapshot.get("widgets") {
        template["widgets"] = widgets.clone();
    }
    if let Some(bindings) = snapshot.get("bindings") {
        template["bindings"] = bindings.clone();
    }
    true
}

/// Build `label_bindings` rows from converted widget props so the print path
/// and older readers keep working.
pub fn bindings_from_widgets(widgets: &Value) -> Value {
    let mut out = Vec::new();
    let Some(list) = widgets.as_array() else { return json!([]); };
    for widget in list {
        let id = widget.get("id").and_then(Value::as_str).unwrap_or("");
        let props = widget.get("props").cloned().unwrap_or(json!({}));
        let source = props.get("source").and_then(Value::as_str).unwrap_or("static");
        if source == "static" || source.is_empty() {
            continue;
        }
        out.push(json!({
            "widget_id": id,
            "source": source,
            "field_id": props.get("field_id").cloned().unwrap_or(Value::Null),
            "builtin_key": props.get("builtin_key").cloned().unwrap_or(Value::Null),
            "format": props.get("format").cloned().unwrap_or(Value::Null),
            "prefix": props.get("prefix").cloned().unwrap_or(Value::Null),
        }));
    }
    json!(out)
}

/// Apply remaining table bindings onto render props. Props win when already set.
pub fn merge_bindings_for_render(props: &mut Value, binding: &Value, field_keys: &[(String, String)]) {
    if props.get("source").and_then(Value::as_str).unwrap_or("").is_empty()
        || props.get("source").and_then(Value::as_str) == Some("static")
    {
        if let Some(source) = binding.get("source").and_then(Value::as_str) {
            props["source"] = json!(source);
        }
    }
    if props.get("field_key").and_then(Value::as_str).unwrap_or("").is_empty() {
        if let Some(fid) = binding.get("field_id").and_then(Value::as_str) {
            if let Some((_, key)) = field_keys.iter().find(|(id, _)| id == fid) {
                props["field_key"] = json!(key);
            }
            if props.get("field_id").and_then(Value::as_str).unwrap_or("").is_empty() {
                props["field_id"] = json!(fid);
            }
        }
    }
    if props.get("builtin_key").and_then(Value::as_str).unwrap_or("").is_empty() {
        if let Some(key) = binding.get("builtin_key").and_then(Value::as_str) {
            props["builtin_key"] = json!(key);
        }
    }
    if props.get("format").and_then(Value::as_str).unwrap_or("").is_empty() {
        if let Some(fmt) = binding.get("format").and_then(Value::as_str) {
            props["format"] = json!(fmt);
        }
    }
    if props.get("prefix").and_then(Value::as_str).unwrap_or("").is_empty() {
        if let Some(prefix) = binding.get("prefix").and_then(Value::as_str) {
            props["prefix"] = json!(prefix);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_legacy() -> Value {
        json!({
            "widgets": [
                {"id": "border", "widget_type": "border", "x": 2, "y": 2, "w": 96, "h": 96, "z": 1, "props": {"fill": false}},
                {"id": "header", "widget_type": "header", "x": 8, "y": 8, "w": 84, "h": 12, "z": 2, "props": {"text": "VISITOR", "font_size": 22}},
                {"id": "div", "widget_type": "divider", "x": 8, "y": 22, "w": 84, "h": 2, "z": 3, "props": {}},
                {"id": "spec", "widget_type": "text", "x": 8, "y": 26, "w": 84, "h": 10, "z": 4, "props": {"text": "QL-800", "font_size": 14}},
                {"id": "when", "widget_type": "text", "x": 8, "y": 40, "w": 84, "h": 8, "z": 5, "props": {}},
                {"id": "who", "widget_type": "text", "x": 8, "y": 50, "w": 84, "h": 8, "z": 6, "props": {}},
                {"id": "qr", "widget_type": "qrcode", "x": 70, "y": 70, "w": 22, "h": 22, "z": 7, "props": {}}
            ],
            "bindings": [
                {"widget_id": "when", "source": "builtin", "builtin_key": "submitted_at", "format": "short_datetime", "prefix": null, "field_id": null},
                {"widget_id": "who", "source": "builtin", "builtin_key": "client_name", "format": null, "prefix": null, "field_id": null},
                {"widget_id": "qr", "source": "builtin", "builtin_key": "record_id", "format": null, "prefix": null, "field_id": null}
            ],
            "options": {}
        })
    }

    #[test]
    fn conversion_canonicalizes_aliases_and_moves_bindings_onto_props() {
        let mut tpl = sample_legacy();
        assert!(convert_legacy_label(&mut tpl, &HashMap::new()));
        let widgets = tpl["widgets"].as_array().unwrap();
        assert_eq!(widgets[0]["widget_type"], "rectangle");
        assert_eq!(widgets[1]["widget_type"], "text");
        assert_eq!(widgets[2]["widget_type"], "rectangle");
        assert_eq!(widgets[2]["props"]["shape_mode"], "line");
        assert_eq!(widgets[6]["widget_type"], "code");
        assert_eq!(widgets[6]["props"]["symbology"], "qr");
        assert_eq!(widgets[4]["props"]["source"], "builtin");
        assert_eq!(widgets[4]["props"]["builtin_key"], "submitted_at");
        assert_eq!(widgets[5]["props"]["builtin_key"], "client_name");
        assert_eq!(widgets[6]["props"]["builtin_key"], "record_id");
    }

    #[test]
    fn conversion_is_idempotent_and_does_not_overwrite_user_edits() {
        let mut tpl = sample_legacy();
        convert_legacy_label(&mut tpl, &HashMap::new());
        tpl["widgets"][4]["props"]["prefix"] = json!("At ");
        tpl["widgets"][4]["props"]["builtin_key"] = json!("submitted_at");
        let once = tpl.clone();
        convert_legacy_label(&mut tpl, &HashMap::new());
        convert_legacy_label(&mut tpl, &HashMap::new());
        assert_eq!(tpl["widgets"][4]["props"]["prefix"], "At ");
        assert_eq!(tpl["widgets"][0]["widget_type"], once["widgets"][0]["widget_type"]);
        assert_eq!(tpl["widgets"][4]["props"]["source"], "builtin");
        assert_eq!(tpl["widgets"], once["widgets"]);
    }

    #[test]
    fn snapshot_round_trip_restores_original_json() {
        let mut tpl = sample_legacy();
        ensure_legacy_snapshot(&mut tpl);
        convert_legacy_label(&mut tpl, &HashMap::new());
        assert_ne!(tpl["widgets"][0]["widget_type"], "border");
        assert!(rollback_legacy_snapshot(&mut tpl));
        assert_eq!(tpl["widgets"][0]["widget_type"], "border");
        assert_eq!(tpl["bindings"].as_array().unwrap().len(), 3);
    }
}
