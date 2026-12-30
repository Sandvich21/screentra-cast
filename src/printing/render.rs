//! Server-side 1-bit label renderer. Designer preview, dashboard reprint, and
//! the printed badge all use this path so the pixels match.

use super::catalog::mm_to_dots;
use super::png1::{decode_png_luma, encode_1bit_png};
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use chrono::{DateTime, Datelike, Timelike, Utc};
use qrcode::QrCode;
use serde_json::Value;
use std::collections::HashMap;

const FONT_REG: &[u8] = include_bytes!("fonts/DejaVuSans.ttf");
const FONT_BOLD: &[u8] = include_bytes!("fonts/DejaVuSans-Bold.ttf");

#[derive(Clone, Debug)]
pub struct RenderSize {
    pub printable_w: i32,
    pub printable_l: i32,
    pub kind: String,
    pub rotation: i32,
}

#[derive(Clone, Debug)]
pub struct RenderWidget {
    pub id: String,
    pub widget_type: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub z: i32,
    pub props: Value,
}

pub struct RenderRequest<'a> {
    pub size: RenderSize,
    pub widgets: &'a [RenderWidget],
    pub values: &'a HashMap<String, String>,
    pub builtins: &'a HashMap<String, String>,
    pub images: &'a HashMap<String, Vec<u8>>,
}

pub fn render_label(req: &RenderRequest<'_>) -> Result<(u32, u32, Vec<u8>), String> {
    let mut width = req.size.printable_w.max(1) as u32;
    let mut height = req.size.printable_l.max(1) as u32;
    if req.size.kind == "continuous" && height < 150 {
        height = mm_to_dots(90.0).max(150) as u32;
    }
    if req.size.rotation == 90 {
        std::mem::swap(&mut width, &mut height);
    }
    let mut canvas = vec![255u8; (width * height) as usize];
    let mut widgets = req.widgets.to_vec();
    widgets.sort_by_key(|w| w.z);
    for widget in &widgets {
        draw_widget(&mut canvas, width, height, widget, req)?;
    }
    if req.size.rotation == 90 {
        canvas = rotate_90(&canvas, width, height);
        std::mem::swap(&mut width, &mut height);
    }
    let png = encode_1bit_png(width, height, &canvas)?;
    Ok((width, height, png))
}

fn draw_widget(
    canvas: &mut [u8],
    width: u32,
    height: u32,
    widget: &RenderWidget,
    req: &RenderRequest<'_>,
) -> Result<(), String> {
    let x = pct(widget.x, width);
    let y = pct(widget.y, height);
    let w = pct(widget.w, width).max(1);
    let h = pct(widget.h, height).max(1);
    let kind = widget.widget_type.as_str();
    match kind {
        "rectangle" | "rect" => {
            let fill = widget.props.get("fill").and_then(Value::as_bool).unwrap_or(false);
            draw_rect(canvas, width, height, x, y, w, h, fill);
        }
        "line" => draw_line(canvas, width, height, x, y, x + w, y + h.max(1) - 1),
        "image" => {
            if let Some(bytes) = req.images.get(&widget.id).or_else(|| {
                widget.props.get("src").and_then(Value::as_str).and_then(|src| req.images.get(src))
            }) {
                blit_image(canvas, width, height, x, y, w, h, bytes, widget)?;
            }
        }
        "qr" => {
            let payload = resolve_text(widget, req);
            draw_qr(canvas, width, height, x, y, w, h, &payload)?;
        }
        _ => {
            let text = resolve_text(widget, req);
            draw_text(canvas, width, height, x, y, w, h, &text, widget)?;
        }
    }
    Ok(())
}

fn resolve_text(widget: &RenderWidget, req: &RenderRequest<'_>) -> String {
    let source = widget.props.get("source").and_then(Value::as_str).unwrap_or("static");
    let prefix = widget.props.get("prefix").and_then(Value::as_str).unwrap_or("");
    let raw = match source {
        "field" => {
            let key = widget.props.get("field_key").and_then(Value::as_str).unwrap_or("");
            req.values.get(key).cloned().unwrap_or_default()
        }
        "builtin" => {
            let key = widget.props.get("builtin_key").and_then(Value::as_str).unwrap_or("");
            req.builtins.get(key).cloned().unwrap_or_default()
        }
        _ => widget
            .props
            .get("text")
            .and_then(Value::as_str)
            .or_else(|| widget.props.get("content").and_then(Value::as_str))
            .unwrap_or("")
            .to_string(),
    };
    let formatted = format_value(&raw, widget.props.get("format").and_then(Value::as_str));
    if prefix.is_empty() { formatted } else { format!("{prefix}{formatted}") }
}

fn format_value(raw: &str, format: Option<&str>) -> String {
    let Some(fmt) = format.filter(|s| !s.is_empty() && *s != "raw") else { return raw.to_string(); };
    let parsed = DateTime::parse_from_rfc3339(raw).ok().map(|d| d.with_timezone(&Utc));
    let Some(dt) = parsed else { return raw.to_string(); };
    match fmt {
        "date_only" | "date_iso" => format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day()),
        "time_24" => format!("{:02}:{:02}", dt.hour(), dt.minute()),
        "time_12" => {
            let h = dt.hour() % 12;
            let h = if h == 0 { 12 } else { h };
            format!("{h}:{:02} {}", dt.minute(), if dt.hour() < 12 { "AM" } else { "PM" })
        }
        "short_datetime" | "medium_datetime" | "datetime_24" => {
            format!("{:04}-{:02}-{:02} {:02}:{:02}", dt.year(), dt.month(), dt.day(), dt.hour(), dt.minute())
        }
        _ => raw.to_string(),
    }
}

fn draw_text(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    text: &str,
    widget: &RenderWidget,
) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let bold = widget.props.get("bold").and_then(Value::as_bool).unwrap_or(false)
        || widget.props.get("font_weight").and_then(Value::as_str) == Some("bold")
        || widget.props.get("fontWeight").and_then(|v| v.as_i64()).unwrap_or(400) >= 600;
    let font = FontRef::try_from_slice(if bold { FONT_BOLD } else { FONT_REG }).map_err(|e| e.to_string())?;
    let mut size = widget.props.get("font_size").and_then(Value::as_f64)
        .or_else(|| widget.props.get("fontSize").and_then(Value::as_f64))
        .unwrap_or(28.0) as f32;
    let autofit = widget.props.get("autofit").and_then(Value::as_bool).unwrap_or(true);
    let align = widget.props.get("align").and_then(Value::as_str).unwrap_or("left");
    let max_lines = widget.props.get("max_lines").and_then(Value::as_u64).unwrap_or(4) as usize;
    loop {
        let lines = wrap_text(&font, size, text, w as f32, max_lines);
        let line_h = size * 1.2;
        let needed = line_h * lines.len() as f32;
        if !autofit || (needed <= h as f32 && lines.iter().all(|line| text_width(&font, size, line) <= w as f32 + 0.5) || size <= 8.0) {
            let mut cy = y as f32 + ((h as f32 - needed) / 2.0).max(0.0);
            for line in lines {
                let tw = text_width(&font, size, &line);
                let tx = match align {
                    "center" => x as f32 + ((w as f32 - tw) / 2.0).max(0.0),
                    "right" => x as f32 + (w as f32 - tw).max(0.0),
                    _ => x as f32,
                };
                blit_text(canvas, cw, ch, &font, size, tx, cy, &line);
                cy += line_h;
            }
            break;
        }
        size -= 1.0;
    }
    Ok(())
}

fn wrap_text(font: &FontRef, size: f32, text: &str, max_w: f32, max_lines: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            let trial = if current.is_empty() { word.to_string() } else { format!("{current} {word}") };
            if text_width(font, size, &trial) <= max_w || current.is_empty() {
                current = trial;
            } else {
                lines.push(current);
                current = word.to_string();
                if lines.len() >= max_lines { break; }
            }
        }
        if !current.is_empty() && lines.len() < max_lines {
            lines.push(current);
        }
        if lines.len() >= max_lines { break; }
    }
    if lines.is_empty() { lines.push(String::new()); }
    lines
}

fn text_width(font: &FontRef, size: f32, text: &str) -> f32 {
    let scaled = font.as_scaled(PxScale::from(size));
    text.chars().map(|c| scaled.h_advance(scaled.glyph_id(c))).sum()
}

fn blit_text(canvas: &mut [u8], cw: u32, ch: u32, font: &FontRef, size: f32, x: f32, y: f32, text: &str) {
    let scale = PxScale::from(size);
    let scaled = font.as_scaled(scale);
    let mut cursor = x;
    let baseline = y + scaled.ascent();
    for c in text.chars() {
        let gid = scaled.glyph_id(c);
        let glyph = gid.with_scale_and_position(scale, ab_glyph::point(cursor, baseline));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, cov| {
                if cov < 0.5 { return; }
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                set_black(canvas, cw, ch, px, py);
            });
        }
        cursor += scaled.h_advance(gid);
    }
}

fn blit_image(
    canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32, w: i32, h: i32, bytes: &[u8], widget: &RenderWidget,
) -> Result<(), String> {
    let (iw, ih, luma) = decode_png_luma(bytes)?;
    let dither = widget.props.get("dither").and_then(Value::as_bool).unwrap_or(false);
    let threshold = widget.props.get("threshold").and_then(Value::as_u64).unwrap_or(128) as u8;
    for dy in 0..h {
        for dx in 0..w {
            let sx = (dx as u32 * iw / w.max(1) as u32).min(iw - 1);
            let sy = (dy as u32 * ih / h.max(1) as u32).min(ih - 1);
            let mut v = luma[(sy * iw + sx) as usize];
            if dither {
                let bayer = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
                let t = (bayer[(dy as usize) % 4][(dx as usize) % 4] * 16) as u8;
                v = if v > t { 255 } else { 0 };
            } else if v < threshold {
                v = 0;
            } else {
                v = 255;
            }
            if v == 0 {
                set_black(canvas, cw, ch, x + dx, y + dy);
            }
        }
    }
    Ok(())
}

fn draw_qr(canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32, w: i32, h: i32, payload: &str) -> Result<(), String> {
    let data = if payload.is_empty() { "SCREENTRA" } else { payload };
    let code = QrCode::new(data.as_bytes()).map_err(|e| format!("qr: {e}"))?;
    let modules = code.width() as i32;
    let side = w.min(h).max(1);
    let scale = (side / modules).max(1);
    let ox = x + (w - modules * scale) / 2;
    let oy = y + (h - modules * scale) / 2;
    for my in 0..modules {
        for mx in 0..modules {
            if code[(mx as usize, my as usize)] == qrcode::Color::Dark {
                for dy in 0..scale {
                    for dx in 0..scale {
                        set_black(canvas, cw, ch, ox + mx * scale + dx, oy + my * scale + dy);
                    }
                }
            }
        }
    }
    Ok(())
}

fn draw_rect(canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32, w: i32, h: i32, fill: bool) {
    for dy in 0..h {
        for dx in 0..w {
            if fill || dy == 0 || dx == 0 || dy == h - 1 || dx == w - 1 {
                set_black(canvas, cw, ch, x + dx, y + dy);
            }
        }
    }
}

fn draw_line(canvas: &mut [u8], cw: u32, ch: u32, x0: i32, y0: i32, x1: i32, y1: i32) {
    let dx = (x1 - x0).abs();
    let dy = -(y1 - y0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    let mut x = x0;
    let mut y = y0;
    loop {
        set_black(canvas, cw, ch, x, y);
        if x == x1 && y == y1 { break; }
        let e2 = 2 * err;
        if e2 >= dy { err += dy; x += sx; }
        if e2 <= dx { err += dx; y += sy; }
    }
}

fn set_black(canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32) {
    if x < 0 || y < 0 || x >= cw as i32 || y >= ch as i32 { return; }
    canvas[(y as u32 * cw + x as u32) as usize] = 0;
}

fn pct(value: f32, total: u32) -> i32 {
    let v = if value > 0.0 && value <= 1.0 { value * 100.0 } else { value };
    ((v / 100.0) * total as f32).round() as i32
}

fn rotate_90(src: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![255u8; src.len()];
    for y in 0..height {
        for x in 0..width {
            let nx = height - 1 - y;
            let ny = x;
            out[(ny * height + nx) as usize] = src[(y * width + x) as usize];
        }
    }
    out
}

pub fn scale_to_fit(src_png: &[u8], dest_w: u32, dest_h: u32) -> Result<Vec<u8>, String> {
    let (sw, sh, luma) = decode_png_luma(src_png)?;
    let mut out = vec![255u8; (dest_w * dest_h) as usize];
    for y in 0..dest_h {
        for x in 0..dest_w {
            let sx = (x * sw / dest_w).min(sw - 1);
            let sy = (y * sh / dest_h).min(sh - 1);
            out[(y * dest_w + x) as usize] = if luma[(sy * sw + sx) as usize] < 128 { 0 } else { 255 };
        }
    }
    encode_1bit_png(dest_w, dest_h, &out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printing::png1::decode_png_luma;

    #[test]
    fn renders_dk1201_printable_dots() {
        let widgets = [RenderWidget {
            id: "t1".into(),
            widget_type: "text".into(),
            x: 5.0, y: 5.0, w: 90.0, h: 20.0, z: 1,
            props: serde_json::json!({"text": "VISITOR", "font_size": 24, "align": "center"}),
        }];
        let req = RenderRequest {
            size: RenderSize { printable_w: 306, printable_l: 991, kind: "die_cut".into(), rotation: 0 },
            widgets: &widgets,
            values: &HashMap::new(),
            builtins: &HashMap::new(),
            images: &HashMap::new(),
        };
        let (w, h, png) = render_label(&req).unwrap();
        assert_eq!((w, h), (306, 991));
        let (dw, dh, pixels) = decode_png_luma(&png).unwrap();
        assert_eq!((dw, dh), (306, 991));
        assert!(pixels.iter().any(|p| *p == 0), "text should mark black pixels");
        assert_eq!(png[24], 1, "1-bit PNG");
    }

    #[test]
    fn rotation_swaps_axes_then_restores_printable_size() {
        let widgets = [RenderWidget {
            id: "t1".into(), widget_type: "text".into(),
            x: 0.0, y: 0.0, w: 100.0, h: 20.0, z: 1,
            props: serde_json::json!({"text": "SIDEWAYS", "font_size": 18}),
        }];
        let req = RenderRequest {
            size: RenderSize { printable_w: 306, printable_l: 991, kind: "die_cut".into(), rotation: 90 },
            widgets: &widgets,
            values: &HashMap::new(),
            builtins: &HashMap::new(),
            images: &HashMap::new(),
        };
        let (w, h, _) = render_label(&req).unwrap();
        assert_eq!((w, h), (306, 991));
    }

    fn render_static_text(props: serde_json::Value) -> Vec<u8> {
        let widgets = [RenderWidget {
            id: "t1".into(),
            widget_type: "text".into(),
            x: 5.0, y: 5.0, w: 90.0, h: 20.0, z: 1,
            props,
        }];
        let req = RenderRequest {
            size: RenderSize { printable_w: 306, printable_l: 991, kind: "die_cut".into(), rotation: 0 },
            widgets: &widgets,
            values: &HashMap::new(),
            builtins: &HashMap::new(),
            images: &HashMap::new(),
        };
        render_label(&req).unwrap().2
    }

    #[test]
    fn static_text_reads_content_when_text_is_absent() {
        let from_content = render_static_text(serde_json::json!({"content": "VISITOR", "font_size": 24, "align": "center"}));
        let from_text = render_static_text(serde_json::json!({"text": "VISITOR", "font_size": 24, "align": "center"}));
        let (_, _, content_pixels) = decode_png_luma(&from_content).unwrap();
        assert!(content_pixels.iter().any(|p| *p == 0), "content fallback should mark black pixels");
        assert_eq!(from_content, from_text);
    }

    #[test]
    fn static_text_prefers_text_over_content() {
        let preferred = render_static_text(serde_json::json!({"text": "VISITOR", "content": "OTHER", "font_size": 24, "align": "center"}));
        let from_text = render_static_text(serde_json::json!({"text": "VISITOR", "font_size": 24, "align": "center"}));
        assert_eq!(preferred, from_text);
    }

    #[test]
    fn printer_test_label_marks_black_pixels_on_dk1201() {
        let widgets = [
            RenderWidget {
                id: "t-title".into(), widget_type: "text".into(),
                x: 4.0, y: 6.0, w: 92.0, h: 18.0, z: 1,
                props: serde_json::json!({"text":"SCREENTRA TEST","font_size":22,"align":"center","bold":true}),
            },
            RenderWidget {
                id: "t-note".into(), widget_type: "text".into(),
                x: 4.0, y: 30.0, w: 92.0, h: 40.0, z: 2,
                props: serde_json::json!({"text":"No visitor data","font_size":16,"align":"center"}),
            },
        ];
        let req = RenderRequest {
            size: RenderSize { printable_w: 306, printable_l: 991, kind: "die_cut".into(), rotation: 0 },
            widgets: &widgets,
            values: &HashMap::new(),
            builtins: &HashMap::new(),
            images: &HashMap::new(),
        };
        let (w, h, png) = render_label(&req).unwrap();
        assert_eq!((w, h), (306, 991));
        let (_, _, pixels) = decode_png_luma(&png).unwrap();
        let black = pixels.iter().filter(|p| **p == 0).count();
        assert!(black > 500, "test label should mark a visible amount of black, got {black}");
    }
}
