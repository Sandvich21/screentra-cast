//! Convert legacy `line` widgets onto the Shape (`rectangle`) element in line mode.
//!
//! Older layouts, labels, and hall-pass badges stored a separate `line` widget
//! (`divider` / `rule` / `separator` aliases). The shared Shape element already
//! has `shape_mode: "line"` plus `line_thickness`, `line_orientation`, and
//! `color`. Conversion keeps position and color, is idempotent, and leaves
//! ordinary rectangles alone. Renderers still accept a leftover `line` type so
//! older payloads keep drawing.

use crate::models::{Widget, WidgetType};
use serde_json::{json, Map, Value};

pub fn is_line_type(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "line" | "divider" | "rule" | "separator"
    )
}

pub fn shape_is_line(props: &Value) -> bool {
    props.get("shape_mode").and_then(Value::as_str) == Some("line")
        || props.get("shape").and_then(Value::as_str) == Some("line")
}

pub fn line_orientation(props: &Value) -> &'static str {
    match props.get("line_orientation").and_then(Value::as_str) {
        Some("vertical") => "vertical",
        _ => "horizontal",
    }
}

/// Stored line color, or black when the color is missing.
pub fn line_color(props: &Value) -> &str {
    props
        .get("color")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("#000000")
}

/// 1-bit print draws ink for a line unless the stored color is white.
/// Missing color is black, matching the old Line default.
pub fn line_draws_ink(props: &Value) -> bool {
    !is_white_color(line_color(props))
}

pub fn is_white_color(raw: &str) -> bool {
    let value = raw.trim().to_ascii_lowercase();
    matches!(
        value.as_str(),
        "#fff" | "#ffffff" | "white" | "rgb(255,255,255)" | "rgba(255,255,255,1)" | "rgba(255, 255, 255, 1)"
    )
}

fn ensure_object(value: &mut Value) -> &mut Map<String, Value> {
    if !value.is_object() {
        *value = json!({});
    }
    value.as_object_mut().expect("object")
}

fn apply_line_props(props: &mut Value) {
    let obj = ensure_object(props);
    obj.entry("shape_mode".to_string())
        .or_insert_with(|| json!("line"));
    if obj.get("shape_mode").and_then(Value::as_str) != Some("line") {
        obj.insert("shape_mode".into(), json!("line"));
    }
    obj.entry("shape".to_string())
        .or_insert_with(|| json!("line"));
    if obj
        .get("line_orientation")
        .and_then(Value::as_str)
        .unwrap_or("")
        .is_empty()
    {
        obj.insert("line_orientation".into(), json!("horizontal"));
    }
    if obj
        .get("color")
        .and_then(Value::as_str)
        .unwrap_or("")
        .is_empty()
    {
        // Old Line widgets with no saved color drew black on labels and hall
        // passes. Missing color becomes black, not the Shape fill default.
        obj.insert("color".into(), json!("#000000"));
    }
    if obj.get("line_thickness").is_none() {
        obj.insert("line_thickness".into(), json!(3));
    }
}

/// Convert one JSON widget in place. Returns true when anything changed.
pub fn convert_widget(widget: &mut Value) -> bool {
    let raw = widget
        .get("widget_type")
        .or_else(|| widget.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !is_line_type(&raw) {
        return false;
    }
    widget["widget_type"] = json!("rectangle");
    if widget.get("type").is_some() {
        widget["type"] = json!("rectangle");
    }
    if widget.get("props").is_none() {
        widget["props"] = json!({});
    }
    apply_line_props(&mut widget["props"]);
    true
}

pub fn convert_widgets(widgets: &mut Value) -> bool {
    let Some(list) = widgets.as_array_mut() else {
        return false;
    };
    let mut changed = false;
    for widget in list {
        if convert_widget(widget) {
            changed = true;
        }
    }
    changed
}

/// Convert a typed layout widget. Position is left unchanged.
pub fn convert_layout_widget(widget: &mut Widget) -> bool {
    if widget.widget_type != WidgetType::Line {
        return false;
    }
    widget.widget_type = WidgetType::Rectangle;
    apply_line_props(&mut widget.props);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_line_and_aliases_keeping_color_and_position() {
        let mut widget = json!({
            "id": "rule",
            "widget_type": "line",
            "x": 8.0,
            "y": 20.0,
            "w": 84.0,
            "h": 4.0,
            "z": 2,
            "props": { "color": "#112233" }
        });
        assert!(convert_widget(&mut widget));
        assert_eq!(widget["widget_type"], "rectangle");
        assert_eq!(widget["props"]["shape_mode"], "line");
        assert_eq!(widget["props"]["shape"], "line");
        assert_eq!(widget["props"]["color"], "#112233");
        assert_eq!(widget["props"]["line_orientation"], "horizontal");
        assert_eq!(widget["x"], 8.0);
        assert_eq!(widget["y"], 20.0);
        assert_eq!(widget["w"], 84.0);
        assert_eq!(widget["h"], 4.0);
        assert!(!convert_widget(&mut widget), "conversion is idempotent");
    }

    #[test]
    fn divider_alias_and_missing_color_become_shape_line() {
        let mut widget = json!({
            "id": "d",
            "type": "divider",
            "widget_type": "divider",
            "props": {}
        });
        assert!(convert_widget(&mut widget));
        assert_eq!(widget["widget_type"], "rectangle");
        assert_eq!(widget["type"], "rectangle");
        assert_eq!(widget["props"]["color"], "#000000");
        assert_eq!(widget["props"]["line_thickness"], 3);
    }

    #[test]
    fn ordinary_rectangles_are_unchanged() {
        let mut widget = json!({
            "widget_type": "rectangle",
            "props": { "shape_mode": "rectangle", "color": "#000000" }
        });
        let before = widget.clone();
        assert!(!convert_widget(&mut widget));
        assert_eq!(widget, before);
    }

    #[test]
    fn typed_layout_widget_keeps_geometry() {
        let mut widget: Widget = serde_json::from_value(json!({
            "id": "ln",
            "widget_type": "line",
            "x": 10.0,
            "y": 12.0,
            "w": 40.0,
            "h": 4.0,
            "z": 1,
            "props": { "color": "#abcdef" }
        }))
        .unwrap();
        assert!(convert_layout_widget(&mut widget));
        assert_eq!(widget.widget_type, WidgetType::Rectangle);
        assert_eq!(widget.x, 10.0);
        assert_eq!(widget.props["shape_mode"], "line");
        assert_eq!(widget.props["color"], "#abcdef");
        assert!(!convert_layout_widget(&mut widget));
    }

    #[test]
    fn missing_color_defaults_to_black_and_white_is_detected() {
        let mut widget = json!({
            "widget_type": "line",
            "props": { "color": "" }
        });
        assert!(convert_widget(&mut widget));
        assert_eq!(widget["props"]["color"], "#000000");
        assert!(line_draws_ink(&widget["props"]));
        assert!(is_white_color("#ffffff"));
        assert!(is_white_color("#FFF"));
        assert!(is_white_color("white"));
        assert!(!is_white_color("#000000"));
        assert!(!line_draws_ink(&json!({ "color": "#ffffff" })));
    }
}
