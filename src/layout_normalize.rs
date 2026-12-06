//! One representation for layout widgets (0.1.13 layout editor work).
//!
//! * Geometry: `x`, `y`, `w`, `h` are **percent of the canvas (0–100)**. Older API clients and test tools wrote
//!   fractions (0–1); a widget whose four values all lie in 0..=1 is read as fractions and scaled. (A real
//!   percent widget that small would be at most 1 % × 1 %, below the editor's minimum size, so the rule is safe.)
//! * Text widgets keep their text in `props.content`; the older `props.text` is accepted and moved there.
//! * Clock widgets use one of the four explicit formats `HH:mm`, `HH:mm:ss`, `hh:mm A`, `hh:mm:ss A`; the template
//!   editor's `12h` / `24h` (+ `show_seconds`) are accepted and translated.
//!
//! The API normalizes every saved layout, and the server normalizes stored layouts once at start
//! (`migrate_layout_representation`), so editor, API, player and client cache all see the same values.

use crate::models::{Layout, Widget, WidgetType};

pub const CLOCK_FORMATS: [&str; 4] = ["HH:mm", "HH:mm:ss", "hh:mm A", "hh:mm:ss A"];

fn is_fraction(v: f32) -> bool {
    v.is_finite() && (0.0..=1.0).contains(&v)
}

/// True when the widget's geometry is in the legacy 0–1 form.
pub fn widget_uses_fractions(w: &Widget) -> bool {
    is_fraction(w.x) && is_fraction(w.y) && is_fraction(w.w) && is_fraction(w.h)
}

fn truthy(value: Option<&serde_json::Value>) -> bool {
    match value {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"),
        Some(serde_json::Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
        _ => false,
    }
}

/// Canonical clock format for a stored `format` (+ optional `show_seconds`).
pub fn canonical_clock_format(format: Option<&str>, show_seconds: bool) -> String {
    let raw = format.unwrap_or("").trim();
    if CLOCK_FORMATS.contains(&raw) {
        return raw.to_string();
    }
    let twelve = matches!(raw.to_ascii_lowercase().as_str(), "12h" | "12" | "12-hour" | "h:mm a" | "h:mm:ss a")
        || raw.contains('A') && raw.contains('h');
    let seconds = show_seconds || raw.contains("ss");
    match (twelve, seconds) {
        (true, true) => "hh:mm:ss A",
        (true, false) => "hh:mm A",
        (false, true) => "HH:mm:ss",
        (false, false) => "HH:mm",
    }
    .to_string()
}

/// Normalize one widget in place; returns true when anything changed.
pub fn normalize_widget(w: &mut Widget) -> bool {
    let mut changed = false;
    if widget_uses_fractions(w) && (w.w > 0.0 || w.h > 0.0) {
        w.x *= 100.0;
        w.y *= 100.0;
        w.w *= 100.0;
        w.h *= 100.0;
        changed = true;
    }
    let Some(props) = w.props.as_object_mut() else { return changed };
    match w.widget_type {
        WidgetType::Text => {
            let has_content = props.get("content").is_some_and(|v| !v.is_null());
            if let Some(text) = props.remove("text") {
                if !has_content {
                    props.insert("content".into(), text);
                }
                changed = true;
            }
        }
        WidgetType::Clock => {
            let format = props.get("format").and_then(|v| v.as_str()).map(str::to_string);
            let show_seconds = truthy(props.get("show_seconds"));
            let canonical = canonical_clock_format(format.as_deref(), show_seconds);
            if format.as_deref() != Some(canonical.as_str()) {
                props.insert("format".into(), serde_json::Value::String(canonical));
                changed = true;
            }
            if props.remove("show_seconds").is_some() {
                changed = true;
            }
        }
        _ => {}
    }
    changed
}

/// Normalize every widget of a layout; returns true when anything changed.
pub fn normalize_layout(layout: &mut Layout) -> bool {
    let mut changed = false;
    for widget in &mut layout.widgets {
        changed |= normalize_widget(widget);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn widget(kind: &str, x: f32, y: f32, w: f32, h: f32, props: serde_json::Value) -> Widget {
        serde_json::from_value(json!({"id": "w", "widget_type": kind, "x": x, "y": y, "w": w, "h": h, "z": 1, "props": props})).unwrap()
    }

    #[test]
    fn fraction_geometry_becomes_percent_and_percent_is_kept() {
        let mut a = widget("text", 0.03, 0.03, 0.6, 0.14, json!({}));
        assert!(normalize_widget(&mut a));
        assert!((a.x - 3.0).abs() < 1e-4 && (a.w - 60.0).abs() < 1e-4 && (a.h - 14.0).abs() < 1e-4);
        let mut b = widget("traffic", 42.15, 32.9, 57.8, 67.0, json!({}));
        assert!(!normalize_widget(&mut b));
        assert_eq!((b.x, b.w), (42.15, 57.8));
        // A percent widget touching the top-left corner but larger than 1 % stays put.
        let mut c = widget("weather", 0.63, 0.83, 41.5, 99.2, json!({}));
        assert!(!normalize_widget(&mut c));
        assert_eq!(c.x, 0.63);
    }

    #[test]
    fn mixed_layout_is_normalized_and_idempotent() {
        let mut layout: Layout = serde_json::from_value(json!({
            "id": "l", "name": "RC test",
            "widgets": [
                {"id": "t", "widget_type": "text", "x": 0.03, "y": 0.03, "w": 0.6, "h": 0.14, "z": 1, "props": {"text": "Hi"}},
                {"id": "c", "widget_type": "clock", "x": 42.1, "y": 0.03, "w": 35.9, "h": 32.9, "z": 1, "props": {"format": "12h", "show_seconds": true}},
            ]
        })).unwrap();
        assert!(normalize_layout(&mut layout));
        assert_eq!(layout.widgets[0].props, json!({"content": "Hi"}));
        assert!((layout.widgets[0].w - 60.0).abs() < 1e-4);
        assert_eq!(layout.widgets[1].props, json!({"format": "hh:mm:ss A"}));
        assert!(!normalize_layout(&mut layout), "second pass must be a no-op");
    }

    #[test]
    fn text_keeps_existing_content_and_clock_formats_translate() {
        let mut t = widget("text", 10.0, 10.0, 20.0, 10.0, json!({"content": "new", "text": "old"}));
        assert!(normalize_widget(&mut t));
        assert_eq!(t.props, json!({"content": "new"}));
        assert_eq!(canonical_clock_format(Some("24h"), false), "HH:mm");
        assert_eq!(canonical_clock_format(Some("24h"), true), "HH:mm:ss");
        assert_eq!(canonical_clock_format(Some("12h"), false), "hh:mm A");
        assert_eq!(canonical_clock_format(Some("hh:mm:ss A"), false), "hh:mm:ss A");
        assert_eq!(canonical_clock_format(None, false), "HH:mm");
        assert_eq!(canonical_clock_format(Some("<script>"), false), "HH:mm");
    }
}
