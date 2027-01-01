//! Built-in printer test label: sized for the loaded roll, versioned, and
//! upgraded only when the stored copy still matches a previous seed.

use super::catalog::{self, BuiltinSize};
use super::jobs;
use super::store::{self, now};
use crate::api::ClientRepository;
use crate::interactive_data::{x, DVal};
use crate::models::{Layout, Widget, WidgetType};
use serde_json::{json, Value};

pub const TEST_TEMPLATE_ID: &str = "label-test-print";
pub const BUILTIN_TEST_VERSION: i64 = 2;
const LEGACY_NAME: &str = "Printer test label";

/// Resolve the size the test label should use: client-reported media first,
/// then the printer's configured size, then DK-1201.
pub fn resolve_test_size_id(printer: &Value) -> String {
    let width = printer["detected_width_mm"].as_i64().unwrap_or(0) as i32;
    let length = printer["detected_length_mm"].as_i64().unwrap_or(0) as i32;
    let media = printer["detected_media_type"].as_str().unwrap_or("");
    if width > 0 {
        if let Some(size) = catalog::match_detected(width, length, media) {
            return size.id.to_string();
        }
    }
    printer["override_size_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| printer["detected_size_id"].as_str().filter(|s| !s.is_empty()))
        .or_else(|| printer["effective_size_id"].as_str().filter(|s| !s.is_empty()))
        .unwrap_or("dk-1201")
        .to_string()
}

/// Landscape (rotation 90) when the label is longer than it is wide, matching
/// the editor's reading orientation. Square, round, and wider-than-long
/// die-cut sizes stay at rotation 0.
pub fn test_label_rotation(kind: &str, width_mm: f64, length_mm: f64) -> i32 {
    if kind == "round" {
        return 0;
    }
    if length_mm > width_mm + 0.4 {
        90
    } else {
        0
    }
}

pub fn rotation_for_size(size: &BuiltinSize) -> i32 {
    let length = size.length_mm.or(size.default_length_mm).unwrap_or(size.width_mm);
    test_label_rotation(size.kind, size.width_mm, length)
}

fn size_length_mm(size: &BuiltinSize) -> f64 {
    size.length_mm.or(size.default_length_mm).unwrap_or(90.0)
}

fn media_caption(size: &BuiltinSize, printer: &Value) -> String {
    let detected_w = printer["detected_width_mm"].as_i64();
    let detected_l = printer["detected_length_mm"].as_i64();
    let detected_type = printer["detected_media_type"].as_str().unwrap_or("").trim();
    let code = size.dk_code.unwrap_or(size.id);
    let kind = if size.kind == "continuous" {
        "continuous"
    } else if size.kind == "round" {
        "round"
    } else {
        "die-cut"
    };
    let dims = if size.kind == "continuous" {
        format!("{} mm {}", trim_mm(size.width_mm), kind)
    } else {
        format!("{}×{} mm {}", trim_mm(size.width_mm), trim_mm(size_length_mm(size)), kind)
    };
    if let (Some(w), Some(l)) = (detected_w, detected_l) {
        if w > 0 {
            let reported = if detected_type.is_empty() {
                format!("{w}×{l} mm")
            } else {
                format!("{w}×{l} mm {detected_type}")
            };
            return format!("{code} {dims} ({reported})");
        }
    }
    format!("{code} {dims}")
}

fn trim_mm(value: f64) -> String {
    if (value - value.round()).abs() < 0.05 {
        format!("{}", value.round() as i32)
    } else {
        format!("{value:.1}")
    }
}

fn printer_caption(printer: &Value) -> String {
    let model = printer["model"].as_str().unwrap_or("").trim();
    let client = printer["client_name"].as_str().unwrap_or("").trim();
    let serial = printer["serial"].as_str().unwrap_or("").trim();
    match (model.is_empty(), client.is_empty()) {
        (false, false) => format!("{model} · {client}"),
        (false, true) if !serial.is_empty() => format!("{model} · {serial}"),
        (false, true) => model.to_string(),
        (true, false) => client.to_string(),
        (true, true) if !serial.is_empty() => serial.to_string(),
        _ => "Printer".into(),
    }
}

fn text_widget(id: &str, x: f32, y: f32, w: f32, h: f32, z: i32, text: &str, font_size: i32) -> Widget {
    Widget {
        id: id.into(),
        widget_type: WidgetType::Text,
        x,
        y,
        w,
        h,
        z,
        props: json!({"text": text, "font_size": font_size, "align": "center", "bold": true, "autofit": true}),
    }
}

fn rect_widget(id: &str, x: f32, y: f32, w: f32, h: f32, z: i32, fill: bool) -> Widget {
    Widget {
        id: id.into(),
        widget_type: WidgetType::Rectangle,
        x,
        y,
        w,
        h,
        z,
        props: json!({"fill": fill}),
    }
}

/// Build the version-2 test label widgets for a size, in editor orientation.
pub fn build_test_widgets(size: &BuiltinSize, printer: &Value) -> (i32, Vec<Widget>) {
    let rotation = rotation_for_size(size);
    let printer_line = printer_caption(printer);
    let media_line = media_caption(size, printer);
    let landscape = rotation == 90 || size.width_mm > size_length_mm(size) + 0.4;
    let square = (size_length_mm(size) - size.width_mm).abs() <= 0.4 || size.kind == "round";

    let mut widgets = vec![
        rect_widget("ltp-border", 2.0, 3.0, 96.0, 94.0, 1, false),
        rect_widget("ltp-mark-tl", 3.0, 4.5, 4.0, 6.0, 2, true),
        rect_widget("ltp-mark-tr", 93.0, 4.5, 4.0, 6.0, 2, true),
        rect_widget("ltp-mark-bl", 3.0, 89.5, 4.0, 6.0, 2, true),
        rect_widget("ltp-mark-br", 93.0, 89.5, 4.0, 6.0, 2, true),
    ];

    if square {
        widgets.push(text_widget("ltp-title", 10.0, 12.0, 80.0, 18.0, 3, "PRINTER TEST", 21));
        widgets.push(text_widget("ltp-printer", 10.0, 32.0, 80.0, 16.0, 4, &printer_line, 21));
        widgets.push(text_widget("ltp-media", 10.0, 50.0, 80.0, 16.0, 5, &media_line, 21));
        widgets.push(datetime_widget(10.0, 68.0, 80.0, 16.0));
    } else if landscape {
        widgets.push(text_widget("ltp-title", 8.0, 8.0, 84.0, 20.0, 3, "PRINTER TEST", 24));
        widgets.push(text_widget("ltp-printer", 8.0, 30.0, 84.0, 16.0, 4, &printer_line, 21));
        widgets.push(text_widget("ltp-media", 8.0, 48.0, 84.0, 16.0, 5, &media_line, 21));
        widgets.push(datetime_widget(8.0, 66.0, 84.0, 18.0));
    } else {
        widgets.push(text_widget("ltp-title", 8.0, 8.0, 84.0, 16.0, 3, "PRINTER TEST", 22));
        widgets.push(text_widget("ltp-printer", 8.0, 26.0, 84.0, 14.0, 4, &printer_line, 21));
        widgets.push(text_widget("ltp-media", 8.0, 42.0, 84.0, 18.0, 5, &media_line, 21));
        widgets.push(datetime_widget(8.0, 64.0, 84.0, 16.0));
    }
    (rotation, widgets)
}

fn datetime_widget(x: f32, y: f32, w: f32, h: f32) -> Widget {
    Widget {
        id: "ltp-when".into(),
        widget_type: WidgetType::DateTime,
        x,
        y,
        w,
        h,
        z: 6,
        props: json!({
            "source": "builtin",
            "builtin_key": "submitted_at",
            "format": "short_datetime",
            "font_size": 19,
            "align": "center",
            "bold": true,
            "autofit": true
        }),
    }
}

fn seed_snapshot(size_id: &str, rotation: i32, widgets: &[Widget]) -> Value {
    json!({
        "name": LEGACY_NAME,
        "size_id": size_id,
        "rotation": rotation,
        "widgets": widgets.iter().map(widget_json).collect::<Vec<_>>(),
    })
}

fn widget_json(widget: &Widget) -> Value {
    json!({
        "id": widget.id,
        "widget_type": serde_json::to_value(&widget.widget_type).unwrap_or(json!("text")),
        "x": widget.x,
        "y": widget.y,
        "w": widget.w,
        "h": widget.h,
        "z": widget.z,
        "props": widget.props,
    })
}

fn options_for_seed(size_id: &str, rotation: i32, widgets: &[Widget]) -> Value {
    json!({
        "builtin_test_version": BUILTIN_TEST_VERSION,
        "builtin_test_seed": seed_snapshot(size_id, rotation, widgets),
    })
}

fn nearly(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.05
}

fn widgets_match_seed(stored: &[Value], seed: &[Value]) -> bool {
    if stored.len() != seed.len() {
        return false;
    }
    let mut stored_sorted = stored.to_vec();
    let mut seed_sorted = seed.to_vec();
    stored_sorted.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    seed_sorted.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    stored_sorted.iter().zip(seed_sorted.iter()).all(|(got, expect)| {
        got["id"] == expect["id"]
            && got["widget_type"] == expect["widget_type"]
            && nearly(got["x"].as_f64().unwrap_or(-1.0), expect["x"].as_f64().unwrap_or(-2.0))
            && nearly(got["y"].as_f64().unwrap_or(-1.0), expect["y"].as_f64().unwrap_or(-2.0))
            && nearly(got["w"].as_f64().unwrap_or(-1.0), expect["w"].as_f64().unwrap_or(-2.0))
            && nearly(got["h"].as_f64().unwrap_or(-1.0), expect["h"].as_f64().unwrap_or(-2.0))
            && got["z"] == expect["z"]
            && props_match(&got["props"], &expect["props"])
    })
}

fn props_match(got: &Value, expect: &Value) -> bool {
    let Some(expect_obj) = expect.as_object() else { return got == expect; };
    let Some(got_obj) = got.as_object() else { return false; };
    if got_obj.len() != expect_obj.len() {
        return false;
    }
    expect_obj.iter().all(|(key, value)| got_obj.get(key) == Some(value))
}

/// The original unversioned seed from rc.30 / earlier: DK-1201, rotation 0,
/// 22/16 pt text, and the two widgets below.
pub fn matches_legacy_v1(template: &Value) -> bool {
    if template["name"].as_str() != Some(LEGACY_NAME) {
        return false;
    }
    if template["size_id"].as_str() != Some("dk-1201") {
        return false;
    }
    if template["rotation"].as_i64().unwrap_or(0) != 0 {
        return false;
    }
    let Some(widgets) = template["widgets"].as_array() else { return false; };
    if widgets.len() != 2 {
        return false;
    }
    let title = widgets.iter().find(|w| w["id"] == "t-title");
    let note = widgets.iter().find(|w| w["id"] == "t-note");
    let (Some(title), Some(note)) = (title, note) else { return false; };
    title["widget_type"].as_str() == Some("text")
        && nearly(title["x"].as_f64().unwrap_or(-1.0), 4.0)
        && nearly(title["y"].as_f64().unwrap_or(-1.0), 6.0)
        && nearly(title["w"].as_f64().unwrap_or(-1.0), 92.0)
        && nearly(title["h"].as_f64().unwrap_or(-1.0), 18.0)
        && title["props"]["text"] == "SCREENTRA TEST"
        && title["props"]["font_size"].as_i64() == Some(22)
        && title["props"]["align"] == "center"
        && title["props"]["bold"] == true
        && note["widget_type"].as_str() == Some("text")
        && nearly(note["x"].as_f64().unwrap_or(-1.0), 4.0)
        && nearly(note["y"].as_f64().unwrap_or(-1.0), 30.0)
        && nearly(note["w"].as_f64().unwrap_or(-1.0), 92.0)
        && nearly(note["h"].as_f64().unwrap_or(-1.0), 40.0)
        && note["props"]["text"] == "No visitor data"
        && note["props"]["font_size"].as_i64() == Some(16)
        && note["props"]["align"] == "center"
}

fn matches_stored_seed(template: &Value) -> bool {
    let Some(seed) = template.get("options").and_then(|o| o.get("builtin_test_seed")) else {
        return false;
    };
    if template["name"] != seed["name"] || template["size_id"] != seed["size_id"] {
        return false;
    }
    if template["rotation"].as_i64().unwrap_or(0) != seed["rotation"].as_i64().unwrap_or(-1) {
        return false;
    }
    let Some(stored) = template["widgets"].as_array() else { return false; };
    let Some(expect) = seed["widgets"].as_array() else { return false; };
    widgets_match_seed(stored, expect)
}

pub fn builtin_is_unmodified(template: &Value) -> bool {
    matches_legacy_v1(template) || matches_stored_seed(template)
}

fn stored_version(template: &Value) -> i64 {
    template
        .get("options")
        .and_then(|o| o.get("builtin_test_version"))
        .and_then(Value::as_i64)
        .unwrap_or(1)
}

async fn write_seed(repo: &ClientRepository, size: &BuiltinSize, printer: &Value) -> Result<(), String> {
    let (rotation, widgets) = build_test_widgets(size, printer);
    let stamp = now();
    let existing = repo.get_layout(TEST_TEMPLATE_ID).await?;
    let layout = Layout {
        id: TEST_TEMPLATE_ID.into(),
        name: LEGACY_NAME.into(),
        widgets,
        interactive: false,
        canvas_orientation: if rotation == 90 { "landscape".into() } else { "portrait".into() },
        folder_id: None,
        page_type: "single".into(),
        timing_mode: "global".into(),
        duration: 15,
        shuffle: false,
        items: vec![],
        created_at: existing.as_ref().map(|l| l.created_at.clone()).unwrap_or(stamp.clone()),
        updated_at: stamp.clone(),
        data_capture: None,
        interactive_theme: None,
        kind: "label".into(),
        publish_at: None,
        expires_at: None,
    };
    let options = options_for_seed(size.id, rotation, &layout.widgets);
    repo.save_layout(&layout).await?;
    let length_mode = "fixed";
    let continuous_length = if size.kind == "continuous" {
        size.default_length_mm.map(|v| v.to_string())
    } else {
        None
    };
    x(
        repo,
        "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, continuous_length_mm, monochrome_preview, options_json, created_at, updated_at)
         VALUES (?1,NULL,?2,?3,?4,CAST(?5 AS text)::double precision,true,?6,?7,?7)
         ON CONFLICT (layout_id) DO UPDATE SET size_id=EXCLUDED.size_id, rotation=EXCLUDED.rotation, length_mode=EXCLUDED.length_mode, continuous_length_mm=EXCLUDED.continuous_length_mm, monochrome_preview=EXCLUDED.monochrome_preview, options_json=EXCLUDED.options_json, updated_at=EXCLUDED.updated_at",
        &[
            DVal::t(TEST_TEMPLATE_ID),
            DVal::t(size.id),
            DVal::i(rotation as i64),
            DVal::t(length_mode),
            DVal::ot(continuous_length.as_deref()),
            DVal::t(options.to_string()),
            DVal::t(&stamp),
        ],
    )
    .await?;
    x(repo, "DELETE FROM label_bindings WHERE layout_id=?1", &[DVal::t(TEST_TEMPLATE_ID)]).await?;
    x(
        repo,
        "INSERT INTO label_bindings (layout_id, widget_id, source, field_id, builtin_key, format, prefix) VALUES (?1,'ltp-when','builtin',NULL,'submitted_at','short_datetime',NULL)",
        &[DVal::t(TEST_TEMPLATE_ID)],
    )
    .await?;
    Ok(())
}

/// Ensure the built-in test template exists and matches this printer's loaded
/// media. User-edited copies, and any template that is a printer default other
/// than the built-in id, are left alone.
pub async fn ensure_test_template(repo: &ClientRepository, printer: &Value) -> Result<String, String> {
    store::ensure_ready(repo).await?;
    let size_id = resolve_test_size_id(printer);
    let size = catalog::builtin_by_id(&size_id)
        .or_else(|| catalog::builtin_by_id("dk-1201"))
        .ok_or("DK-1201 size missing")?;

    match jobs::load_template_raw(repo, TEST_TEMPLATE_ID).await {
        Ok(existing) => {
            if !builtin_is_unmodified(&existing) {
                return Ok(TEST_TEMPLATE_ID.into());
            }
            let (rotation, widgets) = build_test_widgets(size, printer);
            let current_ok = stored_version(&existing) >= BUILTIN_TEST_VERSION
                && existing["size_id"].as_str() == Some(size.id)
                && existing["rotation"].as_i64().unwrap_or(0) == rotation as i64
                && existing["widgets"].as_array().map(|w| widgets_match_seed(w, &widgets.iter().map(widget_json).collect::<Vec<_>>())).unwrap_or(false);
            if current_ok {
                return Ok(TEST_TEMPLATE_ID.into());
            }
            write_seed(repo, size, printer).await?;
        }
        Err(_) => {
            write_seed(repo, size, printer).await?;
        }
    }
    Ok(TEST_TEMPLATE_ID.into())
}

/// Pick the template a test print should use. A printer default is printed as
/// stored and is never rewritten here.
pub async fn template_for_test_print(repo: &ClientRepository, printer: &Value) -> Result<String, String> {
    if crate::printing::normalize_printer_kind(printer["kind"].as_str().unwrap_or("ql")) == crate::printing::PRINTER_KIND_STANDARD {
        if let Some(default_id) = printer["default_template_id"].as_str().filter(|s| !s.is_empty()) {
            if let Ok(template) = jobs::load_template(repo, default_id).await {
                if let Some(size) = store::get_size(repo, template["size_id"].as_str().unwrap_or("")).await? {
                    if catalog::is_office_size_kind(size["kind"].as_str().unwrap_or("")) {
                        return Ok(default_id.to_string());
                    }
                }
            }
        }
        return ensure_office_test_template(repo, printer).await;
    }
    if let Some(default_id) = printer["default_template_id"].as_str().filter(|s| !s.is_empty()) {
        if default_id != TEST_TEMPLATE_ID {
            return Ok(default_id.to_string());
        }
    }
    ensure_test_template(repo, printer).await
}

async fn ensure_office_test_template(repo: &ClientRepository, printer: &Value) -> Result<String, String> {
    store::ensure_ready(repo).await?;
    let size_id = if printer["default_media"].as_str() == Some("a4") { "page-a4" } else { "page-letter" };
    let layout_id = "label-test-print-office";
    let stamp = now();
    let layout = crate::models::Layout {
        id: layout_id.into(),
        name: "Office printer test label".into(),
        widgets: vec![
            crate::models::Widget { id: "otp-title".into(), widget_type: crate::models::WidgetType::Text, x: 20.0, y: 30.0, w: 180.0, h: 24.0, z: 1, props: json!({"text":"OFFICE TEST","font_size":28,"align":"center","bold":true}) },
        ],
        interactive: false,
        canvas_orientation: "portrait".into(),
        folder_id: None,
        page_type: "single".into(),
        timing_mode: "global".into(),
        duration: 15,
        shuffle: false,
        items: vec![],
        created_at: stamp.clone(),
        updated_at: stamp.clone(),
        data_capture: None,
        interactive_theme: None,
        kind: "label".into(),
        publish_at: None,
        expires_at: None,
    };
    repo.save_layout(&layout).await?;
    x(
        repo,
        "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at)
         VALUES (?1,NULL,?2,0,'fixed',false,'{}',?3,?3)
         ON CONFLICT (layout_id) DO UPDATE SET size_id=EXCLUDED.size_id, updated_at=EXCLUDED.updated_at",
        &[DVal::t(layout_id), DVal::t(size_id), DVal::t(&stamp)],
    ).await?;
    Ok(layout_id.into())
}

pub fn render_widgets_for_size(size: &BuiltinSize, printer: &Value) -> (i32, Vec<super::render::RenderWidget>) {
    let (rotation, widgets) = build_test_widgets(size, printer);
    let rendered = widgets
        .into_iter()
        .map(|w| super::render::RenderWidget {
            id: w.id,
            widget_type: serde_json::to_value(&w.widget_type).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| "text".into()),
            x: w.x,
            y: w.y,
            w: w.w,
            h: w.h,
            z: w.z,
            props: w.props,
        })
        .collect();
    (rotation, rendered)
}

pub fn preview_png(size: &BuiltinSize, printer: &Value, builtins: &std::collections::HashMap<String, String>) -> Result<(u32, u32, Vec<u8>), String> {
    let (rotation, widgets) = render_widgets_for_size(size, printer);
    let mut printable_l = size.printable_l;
    if size.kind == "continuous" {
        printable_l = catalog::mm_to_dots(size.default_length_mm.unwrap_or(90.0));
    }
    let req = super::render::RenderRequest {
        size: super::render::RenderSize {
            printable_w: size.printable_w,
            printable_l,
            kind: size.kind.into(),
            rotation,
        },
        widgets: &widgets,
        values: &std::collections::HashMap::new(),
        builtins,
        images: &std::collections::HashMap::new(),
    };
    super::render::render_label_preview(&req)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printing::png1::decode_png_luma;
    use crate::printing::render::{printer_png_to_editor, render_label};
    use serde_json::json;
    use std::collections::HashMap;

    fn sample_printer(width: i64, length: i64, media: &str) -> Value {
        json!({
            "model": "QL-800",
            "client_name": "Front desk",
            "serial": "TESTSERIAL",
            "detected_width_mm": width,
            "detected_length_mm": length,
            "detected_media_type": media,
            "detected_size_id": catalog::match_detected(width as i32, length as i32, media).map(|s| s.id),
        })
    }

    fn ink_bbox(pixels: &[u8], width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
        let mut min_x = width;
        let mut min_y = height;
        let mut max_x = 0;
        let mut max_y = 0;
        let mut any = false;
        for y in 0..height {
            for x in 0..width {
                if pixels[(y * width + x) as usize] == 0 {
                    any = true;
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }
        any.then_some((min_x, min_y, max_x, max_y))
    }

    fn assert_preview_fits(size_id: &str, printer: &Value, expect_rotation: i32, landscape: bool) {
        let size = catalog::builtin_by_id(size_id).unwrap();
        assert_eq!(rotation_for_size(size), expect_rotation, "{size_id} rotation");
        let mut builtins = HashMap::new();
        builtins.insert("submitted_at".into(), "2026-12-30T19:15:00Z".into());
        let (pw, ph, preview) = preview_png(size, printer, &builtins).unwrap();
        let mut printable_l = size.printable_l as u32;
        if size.kind == "continuous" {
            printable_l = catalog::mm_to_dots(size.default_length_mm.unwrap_or(90.0)) as u32;
        }
        let expect = if expect_rotation == 90 {
            (printable_l, size.printable_w as u32)
        } else {
            (size.printable_w as u32, printable_l)
        };
        assert_eq!((pw, ph), expect, "{size_id} preview dots");
        if landscape {
            assert!(pw > ph, "{size_id} preview should read landscape, got {pw}x{ph}");
        }
        let (_, _, pixels) = decode_png_luma(&preview).unwrap();
        let (min_x, min_y, max_x, max_y) = ink_bbox(&pixels, pw, ph).expect("test label ink");
        assert!(min_x >= 2 && min_y >= 2, "{size_id} ink too close to the edge: {min_x},{min_y}");
        assert!(max_x + 2 < pw && max_y + 2 < ph, "{size_id} ink clipped at {max_x},{max_y} of {pw}x{ph}");
        let black = pixels.iter().filter(|p| **p == 0).count();
        assert!(black > 400, "{size_id} should mark visible ink, got {black}");

        let (rotation, widgets) = render_widgets_for_size(size, printer);
        let req = crate::printing::render::RenderRequest {
            size: crate::printing::render::RenderSize {
                printable_w: size.printable_w,
                printable_l: printable_l as i32,
                kind: size.kind.into(),
                rotation,
            },
            widgets: &widgets,
            values: &HashMap::new(),
            builtins: &builtins,
            images: &HashMap::new(),
        };
        let (rw, rh, printer_png) = render_label(&req).unwrap();
        assert_eq!((rw, rh), (size.printable_w as u32, printable_l), "{size_id} printer PNG");
        if rotation == 90 {
            let editor = printer_png_to_editor(&printer_png).unwrap();
            assert_eq!(editor, preview, "{size_id} preview must match printer output rotated back");
        } else {
            assert_eq!(printer_png, preview);
        }
        for widget in &widgets {
            if widget.widget_type == "text" || widget.widget_type == "datetime" {
                let size_pt = widget.props["font_size"].as_i64().unwrap_or(0);
                let min = if widget.widget_type == "datetime" { 19 } else { 21 };
                assert!(size_pt >= min, "{size_id} {} font {size_pt} below default {min}", widget.id);
                assert_eq!(widget.props["bold"], true);
            }
        }
    }

    #[test]
    fn resolve_size_prefers_detected_media_then_configured_then_dk1201() {
        let detected = sample_printer(62, 100, "die_cut");
        assert_eq!(resolve_test_size_id(&detected), "dk-1202");
        let continuous = sample_printer(62, 0, "continuous");
        assert_eq!(resolve_test_size_id(&continuous), "dk-2205");
        let configured = json!({"override_size_id": "dk-1202"});
        assert_eq!(resolve_test_size_id(&configured), "dk-1202");
        assert_eq!(resolve_test_size_id(&json!({})), "dk-1201");
    }

    #[test]
    fn dk1201_test_label_is_landscape_and_inside_printable_area() {
        let printer = sample_printer(29, 90, "die_cut");
        assert_preview_fits("dk-1201", &printer, 90, true);
    }

    #[test]
    fn dk1202_test_label_is_landscape_and_inside_printable_area() {
        let printer = sample_printer(62, 100, "die_cut");
        assert_preview_fits("dk-1202", &printer, 90, true);
    }

    #[test]
    fn continuous_62mm_test_label_is_landscape_and_inside_printable_area() {
        let printer = sample_printer(62, 0, "continuous");
        assert_preview_fits("dk-2205", &printer, 90, true);
    }

    #[test]
    fn square_and_wide_diecut_keep_rotation_zero() {
        assert_eq!(test_label_rotation("die_cut", 23.0, 23.0), 0);
        assert_eq!(test_label_rotation("round", 24.0, 24.0), 0);
        assert_eq!(test_label_rotation("die_cut", 52.0, 29.0), 0);
        assert_eq!(test_label_rotation("die_cut", 29.0, 90.3), 90);
    }

    async fn seed_legacy_v1(repo: &ClientRepository) {
        store::ensure_ready(repo).await.unwrap();
        let stamp = now();
        let layout = Layout {
            id: TEST_TEMPLATE_ID.into(),
            name: LEGACY_NAME.into(),
            widgets: vec![
                Widget { id: "t-title".into(), widget_type: WidgetType::Text, x: 4.0, y: 6.0, w: 92.0, h: 18.0, z: 1, props: json!({"text":"SCREENTRA TEST","font_size":22,"align":"center","bold":true}) },
                Widget { id: "t-note".into(), widget_type: WidgetType::Text, x: 4.0, y: 30.0, w: 92.0, h: 40.0, z: 2, props: json!({"text":"No visitor data","font_size":16,"align":"center"}) },
            ],
            interactive: false,
            canvas_orientation: "portrait".into(),
            folder_id: None,
            page_type: "single".into(),
            timing_mode: "global".into(),
            duration: 15,
            shuffle: false,
            items: vec![],
            created_at: stamp.clone(),
            updated_at: stamp.clone(),
            data_capture: None,
            interactive_theme: None,
            kind: "label".into(),
            publish_at: None,
            expires_at: None,
        };
        repo.save_layout(&layout).await.unwrap();
        x(repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES (?1,NULL,'dk-1201',0,'fixed',true,'{}',?2,?2)", &[DVal::t(TEST_TEMPLATE_ID), DVal::t(&stamp)]).await.unwrap();
    }

    #[tokio::test]
    async fn unmodified_legacy_seed_upgrades_to_loaded_media() {
        let repo = crate::test_db::repo().await;
        seed_legacy_v1(&repo).await;
        let printer = sample_printer(29, 90, "die_cut");
        ensure_test_template(&repo, &printer).await.unwrap();
        let loaded = jobs::load_template_raw(&repo, TEST_TEMPLATE_ID).await.unwrap();
        assert_eq!(loaded["options"]["builtin_test_version"], BUILTIN_TEST_VERSION);
        assert_eq!(loaded["size_id"], "dk-1201");
        assert_eq!(loaded["rotation"], 90);
        assert!(loaded["widgets"].as_array().unwrap().iter().any(|w| w["id"] == "ltp-title"));
        assert!(!matches_legacy_v1(&loaded));
        assert!(builtin_is_unmodified(&loaded));
    }

    #[tokio::test]
    async fn user_edited_test_template_is_left_alone() {
        let repo = crate::test_db::repo().await;
        seed_legacy_v1(&repo).await;
        x(&repo, "UPDATE widgets SET props=?2 WHERE id=?1", &[DVal::t("t-title"), DVal::t(json!({"text":"CUSTOM TEST","font_size":22,"align":"center","bold":true}).to_string())]).await.unwrap();
        let printer = sample_printer(62, 100, "die_cut");
        ensure_test_template(&repo, &printer).await.unwrap();
        let loaded = jobs::load_template_raw(&repo, TEST_TEMPLATE_ID).await.unwrap();
        assert_eq!(loaded["size_id"], "dk-1201");
        assert_eq!(loaded["rotation"], 0);
        let title = loaded["widgets"].as_array().unwrap().iter().find(|w| w["id"] == "t-title").unwrap();
        assert_eq!(title["props"]["text"], "CUSTOM TEST");
        assert!(loaded["options"].get("builtin_test_version").is_none());
    }

    #[tokio::test]
    async fn printer_default_template_is_never_rewritten() {
        let repo = crate::test_db::repo().await;
        store::ensure_ready(&repo).await.unwrap();
        x(&repo, "INSERT INTO clients (id, name, address, last_seen) VALUES ('print-client', 'Front desk', '127.0.0.1', ?1)", &[DVal::t(now())]).await.unwrap();
        let stamp = now();
        let layout = Layout {
            id: "user-default-label".into(),
            name: "QL-800 Test Label".into(),
            widgets: vec![Widget { id: "user-default-title".into(), widget_type: WidgetType::Text, x: 8.0, y: 8.0, w: 84.0, h: 12.0, z: 1, props: json!({"text":"QL-800 TEST","font_size":20,"align":"center","bold":true}) }],
            interactive: false,
            canvas_orientation: "landscape".into(),
            folder_id: None,
            page_type: "single".into(),
            timing_mode: "global".into(),
            duration: 15,
            shuffle: false,
            items: vec![],
            created_at: stamp.clone(),
            updated_at: stamp.clone(),
            data_capture: None,
            interactive_theme: None,
            kind: "label".into(),
            publish_at: None,
            expires_at: None,
        };
        repo.save_layout(&layout).await.unwrap();
        x(&repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES (?1,NULL,'dk-1201',90,'fixed',true,'{}',?2,?2)", &[DVal::t("user-default-label"), DVal::t(&stamp)]).await.unwrap();
        x(&repo, "INSERT INTO printers (id, client_id, connection, model, serial, status, detected_width_mm, detected_length_mm, detected_media_type, detected_size_id, default_template_id, auto_cut, cut_every, enabled, created_at, updated_at) VALUES ('printer-1','print-client','usb','QL-800','SER1','ready',29,90,'die_cut','dk-1201','user-default-label',true,1,true,?1,?1)", &[DVal::t(&stamp)]).await.unwrap();
        let printer = jobs::get_printer(&repo, "printer-1").await.unwrap().unwrap();
        let chosen = template_for_test_print(&repo, &printer).await.unwrap();
        assert_eq!(chosen, "user-default-label");
        let loaded = jobs::load_template_raw(&repo, "user-default-label").await.unwrap();
        assert_eq!(loaded["name"], "QL-800 Test Label");
        assert_eq!(loaded["widgets"][0]["props"]["text"], "QL-800 TEST");
        assert!(repo.get_layout(TEST_TEMPLATE_ID).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_print_enqueue_uses_loaded_media_without_hold() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let data_dir = std::env::temp_dir().join(format!("screentra-test-print-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(data_dir.join("uploads/print-jobs")).unwrap();
        let old = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_dir);
        }
        let repo = crate::test_db::repo().await;
        store::ensure_ready(&repo).await.unwrap();
        x(&repo, "INSERT INTO clients (id, name, address, last_seen) VALUES ('print-client', 'Front desk', '127.0.0.1', ?1)", &[DVal::t(now())]).await.unwrap();
        let stamp = now();
        x(&repo, "INSERT INTO printers (id, client_id, connection, model, serial, status, detected_width_mm, detected_length_mm, detected_media_type, detected_size_id, auto_cut, cut_every, enabled, created_at, updated_at) VALUES ('printer-2','print-client','usb','QL-800','SER2','ready',62,100,'die_cut','dk-1202',true,1,true,?1,?1)", &[DVal::t(&stamp)]).await.unwrap();
        let printer = jobs::get_printer(&repo, "printer-2").await.unwrap().unwrap();
        let template_id = template_for_test_print(&repo, &printer).await.unwrap();
        assert_eq!(template_id, TEST_TEMPLATE_ID);
        let loaded = jobs::load_template(&repo, &template_id).await.unwrap();
        assert_eq!(loaded["size_id"], "dk-1202");
        assert_eq!(loaded["rotation"], 90);
        let job = jobs::enqueue(&repo, jobs::Enqueue {
            template_id,
            table_id: None,
            record_id: None,
            trigger: "test".into(),
            reprint_of: None,
            copies: 1,
            requested_by: Some("tester".into()),
            submitting_client: Some("print-client".into()),
            printer_id: Some("printer-2".into()),
            sample: true,
        }).await.unwrap();
        assert_eq!(job["status"], "queued");
        assert!(job["error_code"].is_null());
        unsafe {
            match old {
                Some(value) => std::env::set_var("SIGNAGE_DATA_DIR", value),
                None => std::env::remove_var("SIGNAGE_DATA_DIR"),
            }
        }
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn write_preview_images_when_requested() {
        let Ok(dir) = std::env::var("SCREENTRA_TEST_LABEL_PREVIEW_DIR") else { return; };
        std::fs::create_dir_all(&dir).unwrap();
        let mut builtins = HashMap::new();
        builtins.insert("submitted_at".into(), "2026-12-30T19:15:00Z".into());
        for (name, size_id, printer) in [
            ("dk-1201", "dk-1201", sample_printer(29, 90, "die_cut")),
            ("dk-1202", "dk-1202", sample_printer(62, 100, "die_cut")),
            ("continuous-62mm", "dk-2205", sample_printer(62, 0, "continuous")),
        ] {
            let size = catalog::builtin_by_id(size_id).unwrap();
            let (_w, _h, png) = preview_png(size, &printer, &builtins).unwrap();
            std::fs::write(std::path::Path::new(&dir).join(format!("test-label-{name}.png")), png).unwrap();
        }
    }
}
