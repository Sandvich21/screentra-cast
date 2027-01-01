//! Server-side 1-bit label renderer. Designer preview, dashboard reprint, and
//! the printed badge all use this path so the pixels match.

use super::catalog::mm_to_dots;
use super::png1::{decode_png_luma, encode_1bit_png};
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use chrono::{DateTime, Datelike, Local, TimeZone, Timelike, Utc};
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
    render_label_oriented(req, true)
}

/// Same pixels as [`render_label`], kept in the editor's reading orientation.
/// Rotation 90 stays landscape so "Preview with sample" matches the label canvas.
pub fn render_label_preview(req: &RenderRequest<'_>) -> Result<(u32, u32, Vec<u8>), String> {
    render_label_oriented(req, false)
}

fn render_label_oriented(req: &RenderRequest<'_>, printer_oriented: bool) -> Result<(u32, u32, Vec<u8>), String> {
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
    if printer_oriented && req.size.rotation == 90 {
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
    let kind = super::convert::canonical_label_type(widget.widget_type.as_str());
    match kind {
        "rectangle" | "rect" => {
            if crate::line_shape::shape_is_line(&widget.props) {
                draw_shape_line(canvas, width, height, x, y, w, h, &widget.props);
            } else {
                let fill = widget.props.get("fill").and_then(Value::as_bool).unwrap_or(false);
                draw_rect(canvas, width, height, x, y, w, h, fill);
            }
        }
        "line" => draw_shape_line(canvas, width, height, x, y, w, h, &widget.props),
        "image" => {
            if let Some(bytes) = req.images.get(&widget.id).or_else(|| {
                widget.props.get("src").and_then(Value::as_str).and_then(|src| req.images.get(src))
            }) {
                blit_image(canvas, width, height, x, y, w, h, bytes, widget)?;
            }
        }
        "qr" | "barcode" | "code" => {
            let payload = resolve_text(widget, req);
            let logo = widget
                .props
                .get("logo_url")
                .or_else(|| widget.props.get("logo"))
                .and_then(Value::as_str)
                .and_then(|url| req.images.get(url).map(Vec::as_slice));
            crate::code_symbol::draw_on_canvas(
                canvas,
                width,
                height,
                x,
                y,
                w,
                h,
                kind,
                &widget.props,
                &payload,
                logo,
            )?;
        }
        "datetime" | "clock" => {
            let mut text = resolve_text(widget, req);
            if text.is_empty() {
                let now = chrono::Utc::now().to_rfc3339();
                text = format_value(&now, widget.props.get("format").and_then(Value::as_str).or(Some("short_datetime")));
            }
            draw_text(canvas, width, height, x, y, w, h, &text, widget)?;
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
    let suffix = widget.props.get("suffix").and_then(Value::as_str).unwrap_or("");
    let raw = match source {
        "field" | "column" | "record" => {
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
    format!("{prefix}{formatted}{suffix}")
}

/// Convert a stored UTC instant into the server's local zone for label text.
/// `TZ` / `/etc/timezone` name the configured zone; conversion uses the
/// process local clock (`chrono::Local`), which follows `TZ` and
/// `/etc/localtime` — the same clock layout schedules already use.
fn localize_label_datetime(dt: DateTime<chrono::FixedOffset>) -> DateTime<Local> {
    dt.with_timezone(&Local)
}

fn format_value(raw: &str, format: Option<&str>) -> String {
    format_value_in(raw, format, None)
}

fn format_value_in(raw: &str, format: Option<&str>, offset: Option<chrono::FixedOffset>) -> String {
    let Some(fmt) = format.filter(|s| !s.is_empty() && *s != "raw") else { return raw.to_string(); };
    let parsed = DateTime::parse_from_rfc3339(raw).ok();
    let Some(parsed) = parsed else { return raw.to_string(); };
    if let Some(offset) = offset {
        return format_datetime(&parsed.with_timezone(&Utc).with_timezone(&offset), fmt, raw);
    }
    format_datetime(&localize_label_datetime(parsed), fmt, raw)
}

fn format_datetime<Tz: TimeZone>(dt: &DateTime<Tz>, fmt: &str, raw: &str) -> String {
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
    let bold = label_text_bold(&widget.props);
    let font = FontRef::try_from_slice(if bold { FONT_BOLD } else { FONT_REG }).map_err(|e| e.to_string())?;
    let mut size = stored_font_size(&widget.props).unwrap_or_else(|| default_label_font_size(widget));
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

/// Saved `font_size` / `fontSize` wins. Missing values use the label defaults
/// shared with the editor: 21 printer dots for text, 19 for date/time.
fn stored_font_size(props: &Value) -> Option<f32> {
    props
        .get("font_size")
        .and_then(Value::as_f64)
        .or_else(|| props.get("fontSize").and_then(Value::as_f64))
        .map(|n| n as f32)
}

fn default_label_font_size(widget: &RenderWidget) -> f32 {
    match super::convert::canonical_label_type(widget.widget_type.as_str()) {
        "datetime" | "clock" | "date" => 19.0,
        _ => 21.0,
    }
}

/// Explicit `bold`, `font_weight`, or `fontWeight` wins. When none is stored,
/// label text draws with the bold face.
fn label_text_bold(props: &Value) -> bool {
    if let Some(bold) = props.get("bold").and_then(Value::as_bool) {
        return bold;
    }
    if let Some(weight) = props.get("font_weight").and_then(Value::as_str) {
        return matches!(weight, "bold" | "semibold" | "extrabold" | "black");
    }
    if let Some(weight) = props.get("fontWeight").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_u64().map(|n| n as i64))
            .or_else(|| v.as_f64().map(|n| n as i64))
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    }) {
        return weight >= 600;
    }
    true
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

/// Code 128B patterns: 11 modules each, values 0–106.
const CODE128: [&str; 107] = [
    "11011001100", "11001101100", "11001100110", "10010011000", "10010001100", "10001001100",
    "10011001000", "10011000100", "10001100100", "11001001000", "11001000100", "11000100100",
    "10110011100", "10011011100", "10011001110", "10111001100", "10011101100", "10011100110",
    "11001110010", "11001011100", "11001001110", "11011100100", "11001110100", "11101101110",
    "11101001100", "11100101100", "11100100110", "11101100100", "11100110100", "11100110010",
    "11011011000", "11011000110", "11000110110", "10100011000", "10001011000", "10001000110",
    "10110001000", "10001101000", "10001100010", "11010001000", "11000101000", "11000100010",
    "10110111000", "10110001110", "10001101110", "10111011000", "10111000110", "10001110110",
    "11101110110", "11010001110", "11000101110", "11011101000", "11011100010", "11011101110",
    "11101011000", "11101000110", "11100010110", "11101101000", "11101100010", "11100011010",
    "11101111010", "11001000010", "11110001010", "10100110000", "10100001100", "10010110000",
    "10010000110", "10000101100", "10000100110", "10110010000", "10110000100", "10011010000",
    "10011000010", "10000110100", "10000110010", "11000010010", "11001010000", "11110111010",
    "11000010100", "10001111010", "10100111100", "10010111100", "10010011110", "10111100100",
    "10011110100", "10011110010", "11110100100", "11110010100", "11110010010", "11011011110",
    "11011110110", "11110110110", "10101111000", "10100011110", "10001011110", "10111101000",
    "10111100010", "11110101000", "11110100010", "10111011110", "10111101110", "11101011110",
    "11110101110", "11010000100", "11010010000", "11010011100", "11000111010",
];

fn code128_values(payload: &str) -> Vec<usize> {
    let data = if payload.is_empty() { "0" } else { payload };
    let mut values = vec![104]; // Start B
    let mut checksum = 104usize;
    for (i, ch) in data.chars().enumerate() {
        let code = ch as u32;
        let value = if (32..=126).contains(&code) { (code - 32) as usize } else { 0 };
        values.push(value);
        checksum += value * (i + 1);
    }
    values.push(checksum % 103);
    values.push(106); // Stop
    values
}

fn draw_barcode(canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32, w: i32, h: i32, payload: &str) {
    let values = code128_values(payload);
    let mut modules = String::new();
    for value in values {
        modules.push_str(CODE128[value.min(106)]);
    }
    modules.push_str("11"); // stop bar
    let quiet = 10;
    let total = modules.len() as i32 + quiet * 2;
    let scale = (w / total.max(1)).max(1);
    let bar_w = total * scale;
    let ox = x + ((w - bar_w) / 2).max(0);
    let top = y + 1;
    let bar_h = (h - 2).max(1);
    for (i, bit) in modules.chars().enumerate() {
        if bit != '1' {
            continue;
        }
        let bx = ox + (quiet + i as i32) * scale;
        for dy in 0..bar_h {
            for dx in 0..scale {
                set_black(canvas, cw, ch, bx + dx, top + dy);
            }
        }
    }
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

fn draw_shape_line(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    props: &Value,
) {
    // 1-bit output follows the stored color: white draws no ink, every other
    // color (and a missing color) draws black, matching the editor preview.
    if !crate::line_shape::line_draws_ink(props) {
        return;
    }
    if crate::line_shape::line_orientation(props) == "vertical" {
        let cx = x + w / 2;
        draw_line(canvas, cw, ch, cx, y, cx, y + h.max(1) - 1);
    } else {
        // Same stroke as the old Line widget: corner to corner of the box.
        draw_line(canvas, cw, ch, x, y, x + w, y + h.max(1) - 1);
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

/// Undo [`rotate_90`] so a printer PNG (printable_w × printable_l) returns to
/// the editor canvas (printable_l × printable_w).
pub fn printer_png_to_editor(png: &[u8]) -> Result<Vec<u8>, String> {
    let (width, height, pixels) = decode_png_luma(png)?;
    let mut editor = vec![255u8; pixels.len()];
    for y in 0..height {
        for x in 0..width {
            let ex = y;
            let ey = width - 1 - x;
            editor[(ey * height + ex) as usize] = pixels[(y * width + x) as usize];
        }
    }
    encode_1bit_png(height, width, &editor)
}

/// Office page/sheet cell render. Color keeps widget colors; greyscale uses
/// the same luma weights as the label editor. The QL 1-bit path is unchanged.
pub fn render_label_office_rgb(req: &RenderRequest<'_>, color: bool) -> Result<(u32, u32, Vec<u8>), String> {
    let width = req.size.printable_w.max(1) as u32;
    let height = req.size.printable_l.max(1) as u32;
    let mut canvas = vec![255u8; (width * height * 3) as usize];
    let mut widgets = req.widgets.to_vec();
    widgets.sort_by_key(|w| w.z);
    for widget in &widgets {
        draw_widget_office(&mut canvas, width, height, widget, req, color)?;
    }
    Ok((width, height, canvas))
}

fn draw_widget_office(
    canvas: &mut [u8],
    width: u32,
    height: u32,
    widget: &RenderWidget,
    req: &RenderRequest<'_>,
    color: bool,
) -> Result<(), String> {
    let x = pct(widget.x, width);
    let y = pct(widget.y, height);
    let w = pct(widget.w, width).max(1);
    let h = pct(widget.h, height).max(1);
    let kind = super::convert::canonical_label_type(widget.widget_type.as_str());
    match kind {
        "rectangle" | "rect" => {
            if crate::line_shape::shape_is_line(&widget.props) {
                draw_shape_line_office(canvas, width, height, x, y, w, h, &widget.props, color);
            } else {
                let fill = widget.props.get("fill").and_then(Value::as_bool).unwrap_or(false);
                let rgb = widget_rgb(&widget.props, color);
                draw_rect_office(canvas, width, height, x, y, w, h, fill, rgb);
            }
        }
        "line" => draw_shape_line_office(canvas, width, height, x, y, w, h, &widget.props, color),
        "image" => {
            if let Some(bytes) = req.images.get(&widget.id).or_else(|| {
                widget.props.get("src").and_then(Value::as_str).and_then(|src| req.images.get(src))
            }) {
                blit_image_office(canvas, width, height, x, y, w, h, bytes, color)?;
            }
        }
        "qr" | "barcode" | "code" => {
            let payload = resolve_text(widget, req);
            let logo = widget
                .props
                .get("logo_url")
                .or_else(|| widget.props.get("logo"))
                .and_then(Value::as_str)
                .and_then(|url| req.images.get(url).map(Vec::as_slice));
            let mut luma = vec![255u8; (width * height) as usize];
            crate::code_symbol::draw_on_canvas(
                &mut luma, width, height, x, y, w, h, kind, &widget.props, &payload, logo,
            )?;
            let fg = widget_rgb(&widget.props, color);
            let bg = widget_bg_rgb(&widget.props, color);
            for py in y.max(0)..(y + h).min(height as i32) {
                for px in x.max(0)..(x + w).min(width as i32) {
                    let dark = luma[(py as u32 * width + px as u32) as usize] == 0;
                    set_rgb(canvas, width, height, px, py, if dark { fg } else { bg });
                }
            }
        }
        "datetime" | "clock" => {
            let mut text = resolve_text(widget, req);
            if text.is_empty() {
                let now = chrono::Utc::now().to_rfc3339();
                text = format_value(&now, widget.props.get("format").and_then(Value::as_str).or(Some("short_datetime")));
            }
            draw_text_office(canvas, width, height, x, y, w, h, &text, widget, color)?;
        }
        _ => {
            let text = resolve_text(widget, req);
            draw_text_office(canvas, width, height, x, y, w, h, &text, widget, color)?;
        }
    }
    Ok(())
}

fn draw_text_office(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    text: &str,
    widget: &RenderWidget,
    color: bool,
) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let bold = label_text_bold(&widget.props);
    let font = FontRef::try_from_slice(if bold { FONT_BOLD } else { FONT_REG }).map_err(|e| e.to_string())?;
    let mut size = stored_font_size(&widget.props).unwrap_or_else(|| default_label_font_size(widget));
    let autofit = widget.props.get("autofit").and_then(Value::as_bool).unwrap_or(true);
    let align = widget.props.get("align").and_then(Value::as_str).unwrap_or("left");
    let max_lines = widget.props.get("max_lines").and_then(Value::as_u64).unwrap_or(4) as usize;
    let rgb = widget_rgb(&widget.props, color);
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
                blit_text_office(canvas, cw, ch, &font, size, tx, cy, &line, rgb);
                cy += line_h;
            }
            break;
        }
        size -= 1.0;
    }
    Ok(())
}

fn blit_text_office(canvas: &mut [u8], cw: u32, ch: u32, font: &FontRef, size: f32, x: f32, y: f32, text: &str, rgb: [u8; 3]) {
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
                set_rgb(canvas, cw, ch, px, py, rgb);
            });
        }
        cursor += scaled.h_advance(gid);
    }
}

fn blit_image_office(
    canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32, w: i32, h: i32, bytes: &[u8], color: bool,
) -> Result<(), String> {
    let img = image::load_from_memory(bytes).map_err(|e| format!("office image: {e}"))?.to_rgb8();
    let (iw, ih) = img.dimensions();
    if iw == 0 || ih == 0 {
        return Ok(());
    }
    for dy in 0..h {
        for dx in 0..w {
            let sx = (dx as u32 * iw / w.max(1) as u32).min(iw - 1);
            let sy = (dy as u32 * ih / h.max(1) as u32).min(ih - 1);
            let p = img.get_pixel(sx, sy).0;
            let rgb = if color { p } else { let y = luma(p[0], p[1], p[2]); [y, y, y] };
            set_rgb(canvas, cw, ch, x + dx, y + dy, rgb);
        }
    }
    Ok(())
}

fn draw_rect_office(canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32, w: i32, h: i32, fill: bool, rgb: [u8; 3]) {
    for dy in 0..h {
        for dx in 0..w {
            if fill || dy == 0 || dx == 0 || dy == h - 1 || dx == w - 1 {
                set_rgb(canvas, cw, ch, x + dx, y + dy, rgb);
            }
        }
    }
}

fn draw_shape_line_office(canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32, w: i32, h: i32, props: &Value, color: bool) {
    let rgb = widget_rgb(props, color);
    if w >= h {
        let cy = y + h / 2;
        for dx in 0..w {
            set_rgb(canvas, cw, ch, x + dx, cy, rgb);
        }
    } else {
        let cx = x + w / 2;
        for dy in 0..h {
            set_rgb(canvas, cw, ch, cx, y + dy, rgb);
        }
    }
}

fn widget_rgb(props: &Value, color: bool) -> [u8; 3] {
    let rgb = parse_hex(props.get("color").and_then(Value::as_str).unwrap_or("#000000"));
    if color { rgb } else { let y = luma(rgb[0], rgb[1], rgb[2]); [y, y, y] }
}

fn widget_bg_rgb(props: &Value, color: bool) -> [u8; 3] {
    if props.get("transparent_bg").and_then(Value::as_bool).unwrap_or(false) {
        return [255, 255, 255];
    }
    let rgb = parse_hex(props.get("background").and_then(Value::as_str).unwrap_or("#ffffff"));
    if color { rgb } else { let y = luma(rgb[0], rgb[1], rgb[2]); [y, y, y] }
}

fn parse_hex(raw: &str) -> [u8; 3] {
    let hex = raw.trim().trim_start_matches('#');
    if hex.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&hex[0..2], 16),
            u8::from_str_radix(&hex[2..4], 16),
            u8::from_str_radix(&hex[4..6], 16),
        ) {
            return [r, g, b];
        }
    }
    [0, 0, 0]
}

fn luma(r: u8, g: u8, b: u8) -> u8 {
    ((r as u32 * 2126 + g as u32 * 7152 + b as u32 * 722) / 10000) as u8
}

fn set_rgb(canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32, rgb: [u8; 3]) {
    if x < 0 || y < 0 || x >= cw as i32 || y >= ch as i32 { return; }
    let i = ((y as u32 * cw + x as u32) * 3) as usize;
    canvas[i] = rgb[0];
    canvas[i + 1] = rgb[1];
    canvas[i + 2] = rgb[2];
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

    fn raster(widgets: &[RenderWidget], values: &HashMap<String, String>, builtins: &HashMap<String, String>) -> Vec<u8> {
        let req = RenderRequest {
            size: RenderSize { printable_w: 306, printable_l: 991, kind: "die_cut".into(), rotation: 0 },
            widgets,
            values,
            builtins,
            images: &HashMap::new(),
        };
        render_label(&req).unwrap().2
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

    fn widget(id: &str, kind: &str, x: f32, y: f32, w: f32, h: f32, z: i32, props: serde_json::Value) -> RenderWidget {
        RenderWidget { id: id.into(), widget_type: kind.into(), x, y, w, h, z, props }
    }

    #[test]
    fn code128_table_has_107_patterns() {
        assert_eq!(CODE128.len(), 107);
        assert!(CODE128.iter().all(|p| p.len() == 11));
    }

    #[test]
    fn legacy_label_elements_match_converted_raster() {
        let mut builtins = HashMap::new();
        builtins.insert("submitted_at".into(), "2026-12-30T15:00:00Z".into());
        builtins.insert("client_name".into(), "Kiosk".into());
        builtins.insert("record_id".into(), "TESTPRNT".into());
        let mut values = HashMap::new();
        values.insert("guest_name".into(), "Sample Guest".into());

        let cases: Vec<(&str, Vec<RenderWidget>, Vec<RenderWidget>)> = vec![
            (
                "text",
                vec![widget("t", "text", 5.0, 5.0, 90.0, 12.0, 1, serde_json::json!({"text":"VISITOR","font_size":22,"align":"center","bold":true}))],
                vec![widget("t", "text", 5.0, 5.0, 90.0, 12.0, 1, serde_json::json!({"text":"VISITOR","font_size":22,"align":"center","bold":true}))],
            ),
            (
                "header-alias",
                vec![widget("h", "header", 5.0, 5.0, 90.0, 12.0, 1, serde_json::json!({"text":"VISITOR","font_size":22,"align":"center"}))],
                vec![widget("h", "text", 5.0, 5.0, 90.0, 12.0, 1, serde_json::json!({"text":"VISITOR","font_size":22,"align":"center"}))],
            ),
            (
                "rectangle-border",
                vec![widget("b", "border", 2.0, 2.0, 96.0, 96.0, 1, serde_json::json!({"fill": false}))],
                vec![widget("b", "rectangle", 2.0, 2.0, 96.0, 96.0, 1, serde_json::json!({"fill": false}))],
            ),
            (
                "line-divider",
                vec![widget("d", "divider", 8.0, 20.0, 84.0, 2.0, 1, serde_json::json!({}))],
                vec![widget("d", "rectangle", 8.0, 20.0, 84.0, 2.0, 1, serde_json::json!({"shape_mode":"line","shape":"line"}))],
            ),
            (
                "qr",
                vec![widget("q", "qrcode", 70.0, 70.0, 22.0, 22.0, 1, serde_json::json!({"source":"builtin","builtin_key":"record_id"}))],
                vec![widget("q", "code", 70.0, 70.0, 22.0, 22.0, 1, serde_json::json!({"source":"builtin","builtin_key":"record_id","symbology":"qr"}))],
            ),
            (
                "field-text",
                vec![widget("n", "text", 8.0, 30.0, 84.0, 10.0, 1, serde_json::json!({"source":"field","field_key":"guest_name","prefix":"Name: ","font_size":16,"autofit":true}))],
                vec![widget("n", "text", 8.0, 30.0, 84.0, 10.0, 1, serde_json::json!({"source":"field","field_key":"guest_name","prefix":"Name: ","font_size":16,"autofit":true}))],
            ),
            (
                "builtin-timestamp",
                vec![widget("w", "text", 8.0, 42.0, 84.0, 8.0, 1, serde_json::json!({"source":"builtin","builtin_key":"submitted_at","format":"short_datetime","font_size":14}))],
                vec![widget("w", "text", 8.0, 42.0, 84.0, 8.0, 1, serde_json::json!({"source":"builtin","builtin_key":"submitted_at","format":"short_datetime","font_size":14}))],
            ),
            (
                "builtin-client",
                vec![widget("c", "text", 8.0, 52.0, 84.0, 8.0, 1, serde_json::json!({"source":"builtin","builtin_key":"client_name","font_size":14}))],
                vec![widget("c", "text", 8.0, 52.0, 84.0, 8.0, 1, serde_json::json!({"source":"builtin","builtin_key":"client_name","font_size":14}))],
            ),
            (
                "image-empty",
                vec![widget("i", "image", 4.0, 4.0, 20.0, 10.0, 1, serde_json::json!({"dither": true}))],
                vec![widget("i", "image", 4.0, 4.0, 20.0, 10.0, 1, serde_json::json!({"dither": true}))],
            ),
        ];

        for (name, before, after) in cases {
            let a = raster(&before, &values, &builtins);
            let b = raster(&after, &values, &builtins);
            assert_eq!(a, b, "legacy {name} raster must match converted shared element");
        }
    }

    #[test]
    fn ql800_fixture_and_visitor_badge_convert_identically() {
        let mut builtins = HashMap::new();
        builtins.insert("submitted_at".into(), "2026-12-30T15:00:00Z".into());
        builtins.insert("client_name".into(), "Front desk".into());
        builtins.insert("record_id".into(), "TESTPRNT".into());
        let values = HashMap::new();

        let ql_before = vec![
            widget("border", "rectangle", 2.0, 2.0, 96.0, 96.0, 1, serde_json::json!({"fill": false})),
            widget("header", "text", 8.0, 8.0, 84.0, 12.0, 2, serde_json::json!({"text":"QL-800 TEST","font_size":20,"align":"center","bold":true})),
            widget("div", "line", 8.0, 22.0, 84.0, 2.0, 3, serde_json::json!({})),
            widget("spec", "text", 8.0, 26.0, 84.0, 10.0, 4, serde_json::json!({"text":"DK-1201 29x90","font_size":14})),
            widget("when", "text", 8.0, 40.0, 84.0, 8.0, 5, serde_json::json!({"source":"builtin","builtin_key":"submitted_at","format":"short_datetime","font_size":14})),
            widget("who", "text", 8.0, 50.0, 84.0, 8.0, 6, serde_json::json!({"source":"builtin","builtin_key":"client_name","font_size":14})),
            widget("char", "text", 8.0, 60.0, 84.0, 8.0, 7, serde_json::json!({"text":"ABC-123","font_size":16,"align":"center"})),
            widget("qr", "qr", 70.0, 72.0, 22.0, 22.0, 8, serde_json::json!({"source":"builtin","builtin_key":"record_id"})),
        ];
        let visitor_before = vec![
            widget("title", "text", 5.0, 5.0, 90.0, 12.0, 1, serde_json::json!({"text":"VISITOR","font_size":22,"align":"center"})),
            widget("name", "text", 8.0, 22.0, 84.0, 14.0, 2, serde_json::json!({"text":"Guest name","font_size":18})),
        ];

        let mut ql_tpl = serde_json::json!({
            "widgets": ql_before.iter().map(|w| serde_json::json!({"id": w.id, "widget_type": w.widget_type, "x": w.x, "y": w.y, "w": w.w, "h": w.h, "z": w.z, "props": w.props})).collect::<Vec<_>>(),
            "bindings": [
                {"widget_id":"when","source":"builtin","builtin_key":"submitted_at","format":"short_datetime"},
                {"widget_id":"who","source":"builtin","builtin_key":"client_name"},
                {"widget_id":"qr","source":"builtin","builtin_key":"record_id"}
            ],
            "options": {}
        });
        crate::printing::convert::convert_legacy_label(&mut ql_tpl, &HashMap::new());
        let ql_after: Vec<RenderWidget> = ql_tpl["widgets"].as_array().unwrap().iter().map(|w| {
            widget(w["id"].as_str().unwrap(), w["widget_type"].as_str().unwrap(), w["x"].as_f64().unwrap() as f32, w["y"].as_f64().unwrap() as f32, w["w"].as_f64().unwrap() as f32, w["h"].as_f64().unwrap() as f32, w["z"].as_i64().unwrap() as i32, w["props"].clone())
        }).collect();
        assert_eq!(raster(&ql_before, &values, &builtins), raster(&ql_after, &values, &builtins), "QL-800 Test Label");

        let mut vis_tpl = serde_json::json!({
            "widgets": visitor_before.iter().map(|w| serde_json::json!({"id": w.id, "widget_type": w.widget_type, "x": w.x, "y": w.y, "w": w.w, "h": w.h, "z": w.z, "props": w.props})).collect::<Vec<_>>(),
            "bindings": [],
            "options": {}
        });
        crate::printing::convert::convert_legacy_label(&mut vis_tpl, &HashMap::new());
        let vis_after: Vec<RenderWidget> = vis_tpl["widgets"].as_array().unwrap().iter().map(|w| {
            widget(w["id"].as_str().unwrap(), w["widget_type"].as_str().unwrap(), w["x"].as_f64().unwrap() as f32, w["y"].as_f64().unwrap() as f32, w["w"].as_f64().unwrap() as f32, w["h"].as_f64().unwrap() as f32, w["z"].as_i64().unwrap() as i32, w["props"].clone())
        }).collect();
        assert_eq!(raster(&visitor_before, &values, &builtins), raster(&vis_after, &values, &builtins), "Visitor badge");
    }

    #[test]
    fn barcode_marks_black_pixels() {
        let widgets = [widget("bc", "barcode", 8.0, 40.0, 84.0, 16.0, 1, serde_json::json!({"text":"ABC-123","source":"static"}))];
        let png = raster(&widgets, &HashMap::new(), &HashMap::new());
        let (_w, _h, pixels) = decode_png_luma(&png).unwrap();
        assert!(pixels.iter().any(|p| *p == 0), "barcode should mark black pixels");
    }

    #[test]
    fn converted_code_matches_legacy_qr_and_barcode_rasters() {
        let mut builtins = HashMap::new();
        builtins.insert("record_id".into(), "TESTPRNT".into());
        let qr_legacy = [widget("q", "qr", 70.0, 70.0, 22.0, 22.0, 1, serde_json::json!({"source":"builtin","builtin_key":"record_id"}))];
        let qr_code = [widget("q", "code", 70.0, 70.0, 22.0, 22.0, 1, serde_json::json!({"source":"builtin","builtin_key":"record_id","symbology":"qr"}))];
        assert_eq!(raster(&qr_legacy, &HashMap::new(), &builtins), raster(&qr_code, &HashMap::new(), &builtins));
        let bc_legacy = [widget("bc", "barcode", 8.0, 40.0, 84.0, 16.0, 1, serde_json::json!({"text":"ABC-123","source":"static"}))];
        let bc_code = [widget("bc", "code", 8.0, 40.0, 84.0, 16.0, 1, serde_json::json!({"text":"ABC-123","source":"static","symbology":"code128"}))];
        assert_eq!(raster(&bc_legacy, &HashMap::new(), &HashMap::new()), raster(&bc_code, &HashMap::new(), &HashMap::new()));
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

    fn text_ink_height(pixels: &[u8], width: u32, height: u32, x0: u32, y0: u32, x1: u32, y1: u32) -> u32 {
        let mut min_y = height;
        let mut max_y = 0;
        let mut any = false;
        for y in y0..y1.min(height) {
            for x in x0..x1.min(width) {
                if pixels[(y * width + x) as usize] == 0 {
                    any = true;
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        if any { max_y - min_y + 1 } else { 0 }
    }

    fn editor_oriented(png: &[u8], rotation: i32) -> (u32, u32, Vec<u8>) {
        let oriented = if rotation == 90 { printer_png_to_editor(png).unwrap() } else { png.to_vec() };
        decode_png_luma(&oriented).unwrap()
    }

    fn render_dk1201(widgets: &[RenderWidget], rotation: i32, builtins: &HashMap<String, String>) -> Vec<u8> {
        let req = RenderRequest {
            size: RenderSize { printable_w: 306, printable_l: 991, kind: "die_cut".into(), rotation },
            widgets,
            values: &HashMap::new(),
            builtins,
            images: &HashMap::new(),
        };
        let (w, h, png) = render_label(&req).unwrap();
        assert_eq!((w, h), (306, 991), "printer PNG must stay DK-1201 printable dots");
        png
    }

    #[test]
    fn editor_layout_matches_printer_output_at_rotation_0_and_90() {
        // Saved the way the label editor stores widgets: percent geometry and
        // font_size in printable dots. Large text sits near the top-left with
        // an asymmetric filled marker so a wrong corner or scale is obvious.
        let widgets = [
            widget("mark", "rectangle", 2.0, 2.0, 10.0, 8.0, 1, serde_json::json!({"fill": true})),
            widget("title", "text", 16.0, 3.0, 70.0, 16.0, 2, serde_json::json!({"text":"TOPLEFT","font_size":48,"align":"left","bold":true,"autofit":false})),
        ];
        for rotation in [0, 90] {
            let png = render_dk1201(&widgets, rotation, &HashMap::new());
            let (w, h, pixels) = editor_oriented(&png, rotation);
            let expect = if rotation == 90 { (991, 306) } else { (306, 991) };
            assert_eq!((w, h), expect, "editor orientation at rotation {rotation}");
            let (min_x, min_y, _, _) = ink_bbox(&pixels, w, h).expect("label should have ink");
            assert!(min_x < w / 5, "marker/text should stay near the editor left edge at rotation {rotation}, min_x={min_x}");
            assert!(min_y < h / 5, "marker/text should stay near the editor top edge at rotation {rotation}, min_y={min_y}");
            // Marker is the top-left filled block. Its ink must occupy that corner.
            let marker_x = ((2.0 / 100.0) * w as f32).round() as u32;
            let marker_y = ((2.0 / 100.0) * h as f32).round() as u32;
            assert_eq!(pixels[(marker_y * w + marker_x) as usize], 0, "asymmetric marker missing from the editor top-left at rotation {rotation}");
            let text_x0 = ((16.0 / 100.0) * w as f32).round() as u32;
            let text_y0 = ((3.0 / 100.0) * h as f32).round() as u32;
            let text_x1 = text_x0 + ((70.0 / 100.0) * w as f32).round() as u32;
            let text_y1 = text_y0 + ((16.0 / 100.0) * h as f32).round() as u32;
            let ink_h = text_ink_height(&pixels, w, h, text_x0, text_y0, text_x1, text_y1);
            // Editor draws font_size printer dots. DejaVu cap height is about
            // 0.7 em, so 48 px text should land near 30–40 dots, not the old
            // 12 CSS-px editor size and not a collapsed autofit speck.
            assert!(ink_h >= 28 && ink_h <= 48, "text height {ink_h} should stay near the editor 48-dot font at rotation {rotation}");
            let preview = render_label_preview(&RenderRequest {
                size: RenderSize { printable_w: 306, printable_l: 991, kind: "die_cut".into(), rotation },
                widgets: &widgets,
                values: &HashMap::new(),
                builtins: &HashMap::new(),
                images: &HashMap::new(),
            }).unwrap();
            assert_eq!((preview.0, preview.1), expect, "preview orientation at rotation {rotation}");
            if rotation == 90 {
                assert_eq!(printer_png_to_editor(&png).unwrap(), preview.2, "preview must match printer output rotated back to the editor");
            } else {
                assert_eq!(png, preview.2);
            }
        }
    }

    #[test]
    fn ql800_and_visitor_fixtures_render_in_editor_orientation() {
        let mut builtins = HashMap::new();
        builtins.insert("submitted_at".into(), "2026-12-30T15:00:00Z".into());
        builtins.insert("client_name".into(), "Front desk".into());
        builtins.insert("record_id".into(), "TESTPRNT".into());
        let ql = [
            widget("border", "rectangle", 2.0, 2.0, 96.0, 96.0, 1, serde_json::json!({"fill": false})),
            widget("header", "text", 8.0, 8.0, 84.0, 12.0, 2, serde_json::json!({"text":"QL-800 TEST","font_size":20,"align":"center","bold":true})),
            widget("div", "line", 8.0, 22.0, 84.0, 2.0, 3, serde_json::json!({})),
            widget("spec", "text", 8.0, 26.0, 84.0, 10.0, 4, serde_json::json!({"text":"DK-1201 29x90","font_size":14})),
            widget("when", "text", 8.0, 40.0, 84.0, 8.0, 5, serde_json::json!({"source":"builtin","builtin_key":"submitted_at","format":"short_datetime","font_size":14})),
            widget("who", "text", 8.0, 50.0, 84.0, 8.0, 6, serde_json::json!({"source":"builtin","builtin_key":"client_name","font_size":14})),
            widget("char", "text", 8.0, 60.0, 84.0, 8.0, 7, serde_json::json!({"text":"ABC-123","font_size":16,"align":"center"})),
            widget("qr", "qr", 70.0, 72.0, 22.0, 22.0, 8, serde_json::json!({"source":"builtin","builtin_key":"record_id"})),
        ];
        let visitor = [
            widget("title", "text", 5.0, 5.0, 90.0, 12.0, 1, serde_json::json!({"text":"VISITOR","font_size":22,"align":"center"})),
            widget("name", "text", 8.0, 22.0, 84.0, 14.0, 2, serde_json::json!({"text":"Guest name","font_size":18})),
        ];
        for (name, widgets, font) in [("QL-800 Test Label", ql.as_slice(), 20.0), ("Visitor badge", visitor.as_slice(), 22.0)] {
            for rotation in [0, 90] {
                let png = render_dk1201(widgets, rotation, &builtins);
                let (w, h, pixels) = editor_oriented(&png, rotation);
                let expect = if rotation == 90 { (991, 306) } else { (306, 991) };
                assert_eq!((w, h), expect, "{name} rotation {rotation}");
                let ink = pixels.iter().filter(|p| **p == 0).count();
                assert!(ink > 200, "{name} rotation {rotation} should mark visible ink, got {ink}");
                let header_y_pct = if name == "Visitor badge" { 5.0 } else { 8.0 };
                let header_h_pct = 12.0;
                let header_y = ((header_y_pct / 100.0) * h as f32).round() as u32;
                let header_h = ((header_h_pct / 100.0) * h as f32).round() as u32;
                // Stay inside the QL-800 border so the frame is not counted as text.
                let inset = if name == "Visitor badge" { 0 } else { ((4.0 / 100.0) * w as f32).round() as u32 };
                let ink_h = text_ink_height(&pixels, w, h, inset, header_y, w.saturating_sub(inset), header_y + header_h + 4);
                assert!(ink_h + 2 >= (font * 0.45) as u32, "{name} rotation {rotation} header height {ink_h} is too small for font {font}");
                assert!(ink_h <= font as u32 + 4, "{name} rotation {rotation} header height {ink_h} exceeds font {font}");
            }
        }
    }

    #[test]
    fn builtin_timestamp_formats_in_eastern_offset_not_utc() {
        let eastern = chrono::FixedOffset::west_opt(5 * 3600).unwrap();
        let formatted = format_value_in("2026-12-30T19:15:00Z", Some("short_datetime"), Some(eastern));
        assert_eq!(formatted, "2026-12-30 14:15", "19:15 UTC must print as 14:15 in US Eastern standard time");
        let utc = format_value_in("2026-12-30T19:15:00Z", Some("short_datetime"), Some(chrono::FixedOffset::east_opt(0).unwrap()));
        assert_eq!(utc, "2026-12-30 19:15");
        assert_ne!(formatted, utc);
    }

    #[test]
    fn builtin_timestamp_uses_server_local_zone() {
        let raw = "2026-12-30T19:15:00Z";
        let formatted = format_value(raw, Some("short_datetime"));
        let local = DateTime::parse_from_rfc3339(raw).unwrap().with_timezone(&Local);
        let expect = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            local.year(),
            local.month(),
            local.day(),
            local.hour(),
            local.minute()
        );
        assert_eq!(formatted, expect, "built-in timestamp must follow the server local zone");
        let offset = *local.offset();
        assert_eq!(
            format_value_in(raw, Some("short_datetime"), Some(offset)),
            formatted
        );
    }

    #[test]
    fn printer_test_label_marks_black_pixels_on_dk1201() {
        let printer = serde_json::json!({
            "model": "QL-800",
            "client_name": "Front desk",
            "detected_width_mm": 29,
            "detected_length_mm": 90,
            "detected_media_type": "die_cut",
        });
        let size = crate::printing::catalog::builtin_by_id("dk-1201").unwrap();
        let mut builtins = HashMap::new();
        builtins.insert("submitted_at".into(), "2026-12-30T19:15:00Z".into());
        let (w, h, png) = crate::printing::test_label::preview_png(size, &printer, &builtins).unwrap();
        assert_eq!((w, h), (991, 306), "DK-1201 test label preview is landscape");
        let (_, _, pixels) = decode_png_luma(&png).unwrap();
        let black = pixels.iter().filter(|p| **p == 0).count();
        assert!(black > 500, "test label should mark a visible amount of black, got {black}");
    }

    fn ink_count(png: &[u8]) -> usize {
        let (_, _, pixels) = decode_png_luma(png).unwrap();
        pixels.iter().filter(|p| **p == 0).count()
    }

    #[test]
    fn missing_label_text_defaults_are_larger_and_bold() {
        let missing = render_static_text(serde_json::json!({"text": "VISITOR", "align": "center", "autofit": false}));
        let explicit_default = render_static_text(serde_json::json!({"text": "VISITOR", "align": "center", "autofit": false, "font_size": 21, "bold": true}));
        let old_editor_default = render_static_text(serde_json::json!({"text": "VISITOR", "align": "center", "autofit": false, "font_size": 18, "bold": false}));
        let old_server_fallback = render_static_text(serde_json::json!({"text": "VISITOR", "align": "center", "autofit": false, "font_size": 28, "bold": false}));
        assert_eq!(missing, explicit_default, "missing font_size/weight must match 21-dot bold");
        assert_ne!(missing, old_editor_default, "new defaults must not keep 18-dot regular");
        assert_ne!(missing, old_server_fallback, "server fallback must match the editor, not the old 28-dot regular face");
        assert!(ink_count(&missing) > ink_count(&old_editor_default), "bold 21-dot text should mark more ink than 18-dot regular");

        let datetime_missing = {
            let widgets = [widget("when", "datetime", 8.0, 40.0, 84.0, 12.0, 1, serde_json::json!({"source":"builtin","builtin_key":"submitted_at","format":"short_datetime","autofit":false}))];
            let mut builtins = HashMap::new();
            builtins.insert("submitted_at".into(), "2026-12-30T15:00:00Z".into());
            raster(&widgets, &HashMap::new(), &builtins)
        };
        let datetime_default = {
            let widgets = [widget("when", "datetime", 8.0, 40.0, 84.0, 12.0, 1, serde_json::json!({"source":"builtin","builtin_key":"submitted_at","format":"short_datetime","autofit":false,"font_size":19,"bold":true}))];
            let mut builtins = HashMap::new();
            builtins.insert("submitted_at".into(), "2026-12-30T15:00:00Z".into());
            raster(&widgets, &HashMap::new(), &builtins)
        };
        assert_eq!(datetime_missing, datetime_default, "missing date/time size/weight must match 19-dot bold");
    }

    #[test]
    fn explicit_label_font_size_and_weight_override_defaults() {
        let saved = render_static_text(serde_json::json!({"text": "VISITOR", "align": "center", "autofit": false, "font_size": 14, "bold": false}));
        let defaulted = render_static_text(serde_json::json!({"text": "VISITOR", "align": "center", "autofit": false}));
        let same_size_regular = render_static_text(serde_json::json!({"text": "VISITOR", "align": "center", "autofit": false, "font_size": 14}));
        assert_ne!(saved, defaulted, "an explicit 14-dot regular save must not pick up the new defaults");
        assert_ne!(saved, same_size_regular, "bold:false must keep the regular face even when size is stored");
        let weight_normal = render_static_text(serde_json::json!({"text": "VISITOR", "align": "center", "autofit": false, "font_size": 14, "font_weight": "normal"}));
        assert_eq!(saved, weight_normal, "font_weight normal must override the bold default");
        let kept_size = render_static_text(serde_json::json!({"text": "VISITOR", "align": "center", "autofit": false, "font_size": 18, "bold": true}));
        let default_size_bold = render_static_text(serde_json::json!({"text": "VISITOR", "align": "center", "autofit": false, "bold": true}));
        assert_ne!(kept_size, default_size_bold, "a stored font_size of 18 must stay 18");
    }

}
