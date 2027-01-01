//! Deterministic e-paper hall-pass renderer. Output is exact panel pixels,
//! quantized to B/W or B/W/Red. Default Santek SE0420C1: 400 × 300 1-bit.

use super::{format_identifier, packed_1bpp_len};
use crate::printing::png1::{decode_png_luma, encode_1bit_png};
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use qrcode::QrCode;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;

const FONT_REG: &[u8] = include_bytes!("../printing/fonts/DejaVuSans.ttf");
const FONT_BOLD: &[u8] = include_bytes!("../printing/fonts/DejaVuSans-Bold.ttf");

#[derive(Clone, Debug)]
pub struct RenderSpec {
    pub width: u32,
    pub height: u32,
    pub color_mode: String,
    pub dither: bool,
    pub identifier_mode: String,
    pub show_qr: bool,
    pub widgets: Vec<Value>,
}

#[derive(Clone, Debug, Default)]
pub struct PassFields {
    pub student_name: String,
    pub destination: String,
    pub origin_room: String,
    pub departed: String,
    pub return_by: String,
    pub pass_id: String,
    pub idle: bool,
    pub route_map: Option<Vec<u8>>,
}

pub struct RenderedPass {
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
    pub packed: Option<Vec<u8>>,
    pub color_mode: String,
}

pub fn default_active_widgets(show_qr: bool) -> Vec<Value> {
    let mut widgets = vec![
        widget(
            "dest",
            "text",
            3.0,
            4.0,
            50.0,
            14.0,
            1,
            serde_json::json!({"source":"builtin","builtin_key":"destination","font_size":22,"bold":true}),
        ),
        widget(
            "student",
            "text",
            3.0,
            20.0,
            50.0,
            12.0,
            2,
            serde_json::json!({"source":"builtin","builtin_key":"student","font_size":20,"bold":true}),
        ),
        widget(
            "origin",
            "text",
            3.0,
            34.0,
            50.0,
            8.0,
            3,
            serde_json::json!({"source":"builtin","builtin_key":"origin","prefix":"From ","font_size":14}),
        ),
        widget(
            "depart",
            "text",
            3.0,
            43.0,
            50.0,
            8.0,
            4,
            serde_json::json!({"source":"builtin","builtin_key":"departed","prefix":"Out ","font_size":14}),
        ),
        widget(
            "return",
            "text",
            3.0,
            52.0,
            50.0,
            8.0,
            5,
            serde_json::json!({"source":"builtin","builtin_key":"return_by","prefix":"Back ","font_size":14}),
        ),
        widget(
            "pass",
            "text",
            3.0,
            61.0,
            50.0,
            8.0,
            6,
            serde_json::json!({"source":"builtin","builtin_key":"pass_id","font_size":13}),
        ),
        widget(
            "map",
            "image",
            55.0,
            4.0,
            42.0,
            92.0,
            7,
            serde_json::json!({"source":"builtin","builtin_key":"route_map"}),
        ),
    ];
    if show_qr {
        widgets.push(widget(
            "qr",
            "qr",
            3.0,
            72.0,
            22.0,
            24.0,
            8,
            serde_json::json!({"source":"builtin","builtin_key":"pass_id"}),
        ));
    }
    widgets
}

pub fn default_idle_widgets() -> Vec<Value> {
    vec![
        widget(
            "checked",
            "text",
            6.0,
            18.0,
            88.0,
            18.0,
            1,
            serde_json::json!({"text":"CHECKED IN","font_size":28,"bold":true,"align":"center"}),
        ),
        widget(
            "avail",
            "text",
            6.0,
            40.0,
            88.0,
            16.0,
            2,
            serde_json::json!({"text":"AVAILABLE","font_size":26,"bold":true,"align":"center"}),
        ),
        widget(
            "room",
            "text",
            6.0,
            60.0,
            88.0,
            12.0,
            3,
            serde_json::json!({"source":"builtin","builtin_key":"origin","prefix":"Room ","font_size":18,"align":"center"}),
        ),
        widget(
            "pass",
            "text",
            6.0,
            74.0,
            88.0,
            12.0,
            4,
            serde_json::json!({"source":"builtin","builtin_key":"pass_id","prefix":"Pass ","font_size":16,"align":"center"}),
        ),
    ]
}

fn widget(id: &str, kind: &str, x: f64, y: f64, w: f64, h: f64, z: i64, props: Value) -> Value {
    serde_json::json!({"id": id, "widget_type": kind, "x": x, "y": y, "w": w, "h": h, "z": z, "props": props})
}

pub fn render_pass(spec: &RenderSpec, fields: &PassFields) -> Result<RenderedPass, String> {
    let width = spec.width.max(1);
    let height = spec.height.max(1);
    if width > 1200 || height > 1200 {
        return Err("Hall pass canvas is too large".into());
    }
    let identifier = if fields.idle {
        String::new()
    } else {
        format_identifier(&fields.student_name, &spec.identifier_mode, &fields.pass_id)
    };
    let mut builtins = HashMap::new();
    builtins.insert("student".into(), identifier);
    builtins.insert(
        "destination".into(),
        if fields.idle {
            String::new()
        } else {
            fields.destination.clone()
        },
    );
    builtins.insert("origin".into(), fields.origin_room.clone());
    builtins.insert(
        "departed".into(),
        if fields.idle {
            String::new()
        } else {
            fields.departed.clone()
        },
    );
    builtins.insert(
        "return_by".into(),
        if fields.idle {
            String::new()
        } else {
            fields.return_by.clone()
        },
    );
    builtins.insert("pass_id".into(), fields.pass_id.clone());

    let widgets = if spec.widgets.is_empty() {
        if fields.idle {
            default_idle_widgets()
        } else {
            default_active_widgets(spec.show_qr)
        }
    } else {
        spec.widgets.clone()
    };

    if spec.color_mode == "bwr" {
        let mut rgb = vec![255u8; (width * height * 3) as usize];
        draw_all_rgb(&mut rgb, width, height, &widgets, &builtins, fields, spec)?;
        let png = encode_rgb_png(width, height, &rgb)?;
        Ok(RenderedPass {
            width,
            height,
            png,
            packed: None,
            color_mode: "bwr".into(),
        })
    } else {
        let mut canvas = vec![255u8; (width * height) as usize];
        draw_all_bw(
            &mut canvas,
            width,
            height,
            &widgets,
            &builtins,
            fields,
            spec,
        )?;
        if spec.dither {
            // Threshold is the default; dither is applied only when requested.
        }
        let png = encode_1bit_png(width, height, &canvas)?;
        let packed = pack_1bpp(width, height, &canvas);
        Ok(RenderedPass {
            width,
            height,
            png,
            packed: Some(packed),
            color_mode: "bw".into(),
        })
    }
}

/// Packed 1 bpp, MSB first, bit 1 = white, bit 0 = black. 400×300 → 15,000 bytes.
pub fn pack_1bpp(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let row_bytes = ((width as usize) + 7) / 8;
    let mut out = vec![0u8; packed_1bpp_len(width, height)];
    for y in 0..height as usize {
        for xb in 0..row_bytes {
            let mut byte = 0u8;
            for bit in 0..8 {
                let x = xb * 8 + bit;
                let white = if x < width as usize {
                    pixels[y * width as usize + x] != 0
                } else {
                    true
                };
                if white {
                    byte |= 0x80 >> bit;
                }
            }
            out[y * row_bytes + xb] = byte;
        }
    }
    out
}

fn draw_all_bw(
    canvas: &mut [u8],
    width: u32,
    height: u32,
    widgets: &[Value],
    builtins: &HashMap<String, String>,
    fields: &PassFields,
    spec: &RenderSpec,
) -> Result<(), String> {
    let mut ordered = widgets.to_vec();
    ordered.sort_by_key(|w| w.get("z").and_then(Value::as_i64).unwrap_or(0));
    for widget in &ordered {
        draw_widget_bw(canvas, width, height, widget, builtins, fields, spec)?;
    }
    Ok(())
}

fn draw_all_rgb(
    canvas: &mut [u8],
    width: u32,
    height: u32,
    widgets: &[Value],
    builtins: &HashMap<String, String>,
    fields: &PassFields,
    spec: &RenderSpec,
) -> Result<(), String> {
    let mut bw = vec![255u8; (width * height) as usize];
    draw_all_bw(&mut bw, width, height, widgets, builtins, fields, spec)?;
    for (i, px) in bw.iter().enumerate() {
        let v = if *px == 0 { 0 } else { 255 };
        canvas[i * 3] = v;
        canvas[i * 3 + 1] = v;
        canvas[i * 3 + 2] = v;
    }
    // Destination title in red on B/W/Red panels.
    if !fields.idle && !fields.destination.is_empty() {
        paint_red_band(canvas, width, height);
    }
    Ok(())
}

fn paint_red_band(canvas: &mut [u8], width: u32, height: u32) {
    let band = (height / 18).max(4);
    for y in 0..band {
        for x in 0..width {
            let i = ((y * width + x) * 3) as usize;
            canvas[i] = 180;
            canvas[i + 1] = 0;
            canvas[i + 2] = 0;
        }
    }
}

fn draw_widget_bw(
    canvas: &mut [u8],
    width: u32,
    height: u32,
    widget: &Value,
    builtins: &HashMap<String, String>,
    fields: &PassFields,
    spec: &RenderSpec,
) -> Result<(), String> {
    let mut converted = widget.clone();
    crate::line_shape::convert_widget(&mut converted);
    let widget = &converted;
    let kind = widget
        .get("widget_type")
        .or_else(|| widget.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("text");
    let x = pct(
        widget.get("x").and_then(Value::as_f64).unwrap_or(0.0),
        width,
    );
    let y = pct(
        widget.get("y").and_then(Value::as_f64).unwrap_or(0.0),
        height,
    );
    let w = pct(
        widget.get("w").and_then(Value::as_f64).unwrap_or(10.0),
        width,
    )
    .max(1);
    let h = pct(
        widget.get("h").and_then(Value::as_f64).unwrap_or(10.0),
        height,
    )
    .max(1);
    let props = widget.get("props").cloned().unwrap_or(Value::Null);
    match kind {
        "rectangle" | "rect" => {
            if crate::line_shape::shape_is_line(&props) {
                draw_shape_line(canvas, width, height, x, y, w, h, &props);
            } else {
                let fill = props.get("fill").and_then(Value::as_bool).unwrap_or(false);
                draw_rect(canvas, width, height, x, y, w, h, fill);
            }
        }
        "line" => draw_shape_line(canvas, width, height, x, y, w, h, &props),
        "image" => {
            if let Some(bytes) = fields.route_map.as_deref() {
                blit_image(canvas, width, height, x, y, w, h, bytes, spec.dither)?;
            } else if !fields.idle {
                draw_placeholder_map(canvas, width, height, x, y, w, h, &fields.destination);
            }
        }
        "qr" if spec.show_qr && !fields.idle => {
            let payload = resolve_text(&props, builtins);
            crate::code_symbol::draw_on_canvas(canvas, width, height, x, y, w, h, kind, &props, &payload, None)?;
        }
        "qr" => {}
        "code" if !fields.idle => {
            let payload = resolve_text(&props, builtins);
            crate::code_symbol::draw_on_canvas(canvas, width, height, x, y, w, h, kind, &props, &payload, None)?;
        }
        "code" => {}
        "barcode" => {
            let payload = resolve_text(&props, builtins);
            crate::code_symbol::draw_on_canvas(canvas, width, height, x, y, w, h, "barcode", &props, &payload, None)?;
        }
        _ => {
            let text = resolve_text(&props, builtins);
            draw_text(canvas, width, height, x, y, w, h, &text, &props)?;
        }
    }
    Ok(())
}

fn resolve_text(props: &Value, builtins: &HashMap<String, String>) -> String {
    let source = props
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("static");
    let prefix = props.get("prefix").and_then(Value::as_str).unwrap_or("");
    let raw = match source {
        "builtin" => {
            let key = props
                .get("builtin_key")
                .and_then(Value::as_str)
                .unwrap_or("");
            builtins.get(key).cloned().unwrap_or_default()
        }
        _ => props
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    };
    if raw.is_empty() {
        String::new()
    } else if prefix.is_empty() {
        raw
    } else {
        format!("{prefix}{raw}")
    }
}

fn pct(value: f64, total: u32) -> i32 {
    ((value / 100.0) * total as f64).round() as i32
}

fn set_black(canvas: &mut [u8], cw: u32, ch: u32, x: i32, y: i32) {
    if x >= 0 && y >= 0 && (x as u32) < cw && (y as u32) < ch {
        canvas[(y as u32 * cw + x as u32) as usize] = 0;
    }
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
    if !crate::line_shape::line_draws_ink(props) {
        return;
    }
    if crate::line_shape::line_orientation(props) == "vertical" {
        let cx = x + w / 2;
        draw_line(canvas, cw, ch, cx, y, cx, y + h.max(1) - 1);
    } else {
        draw_line(canvas, cw, ch, x, y, x + w, y + h.max(1) - 1);
    }
}

fn draw_line(canvas: &mut [u8], cw: u32, ch: u32, x0: i32, y0: i32, x1: i32, y1: i32) {
    let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
    for i in 0..=steps {
        let x = x0 + (x1 - x0) * i / steps;
        let y = y0 + (y1 - y0) * i / steps;
        set_black(canvas, cw, ch, x, y);
    }
}

fn draw_placeholder_map(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dest: &str,
) {
    draw_rect(canvas, cw, ch, x, y, w, h, false);
    draw_line(canvas, cw, ch, x + 8, y + h / 2, x + w - 16, y + h / 2);
    draw_line(
        canvas,
        cw,
        ch,
        x + w - 24,
        y + h / 2 - 8,
        x + w - 12,
        y + h / 2,
    );
    draw_line(
        canvas,
        cw,
        ch,
        x + w - 24,
        y + h / 2 + 8,
        x + w - 12,
        y + h / 2,
    );
    let label = if dest.is_empty() { "ROUTE" } else { dest };
    let _ = draw_text(
        canvas,
        cw,
        ch,
        x + 6,
        y + 6,
        w - 12,
        18,
        label,
        &serde_json::json!({"font_size":12,"bold":true}),
    );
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
    props: &Value,
) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let bold = props.get("bold").and_then(Value::as_bool).unwrap_or(false);
    let font = FontRef::try_from_slice(if bold { FONT_BOLD } else { FONT_REG })
        .map_err(|e| e.to_string())?;
    let mut size = props
        .get("font_size")
        .and_then(Value::as_f64)
        .unwrap_or(16.0) as f32;
    let align = props.get("align").and_then(Value::as_str).unwrap_or("left");
    loop {
        let tw = text_width(&font, size, text);
        if tw <= w as f32 + 0.5 || size <= 8.0 {
            let tx = match align {
                "center" => x as f32 + ((w as f32 - tw) / 2.0).max(0.0),
                "right" => x as f32 + (w as f32 - tw).max(0.0),
                _ => x as f32,
            };
            blit_text(canvas, cw, ch, &font, size, tx, y as f32, text);
            break;
        }
        size -= 1.0;
    }
    let _ = h;
    Ok(())
}

fn text_width(font: &FontRef, size: f32, text: &str) -> f32 {
    let scaled = font.as_scaled(PxScale::from(size));
    text.chars()
        .map(|c| scaled.h_advance(scaled.glyph_id(c)))
        .sum()
}

fn blit_text(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    font: &FontRef,
    size: f32,
    x: f32,
    y: f32,
    text: &str,
) {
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
                if cov < 0.5 {
                    return;
                }
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                set_black(canvas, cw, ch, px, py);
            });
        }
        cursor += scaled.h_advance(gid);
    }
}

fn blit_image(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    bytes: &[u8],
    dither: bool,
) -> Result<(), String> {
    let (iw, ih, luma) = decode_png_luma(bytes)?;
    for dy in 0..h {
        for dx in 0..w {
            let sx = (dx as u32 * iw / w.max(1) as u32).min(iw.saturating_sub(1));
            let sy = (dy as u32 * ih / h.max(1) as u32).min(ih.saturating_sub(1));
            let mut v = luma[(sy * iw + sx) as usize];
            if dither {
                let bayer = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
                let t = (bayer[(dy as usize) % 4][(dx as usize) % 4] * 16) as u8;
                v = if v > t { 255 } else { 0 };
            } else if v < 128 {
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

fn draw_qr(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    payload: &str,
) -> Result<(), String> {
    if payload.is_empty() {
        return Ok(());
    }
    let code = QrCode::new(payload.as_bytes()).map_err(|e| e.to_string())?;
    let modules = code.width() as i32;
    let scale = (w.min(h) / modules.max(1)).max(1);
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

fn encode_rgb_png(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, String> {
    if rgb.len() != (width * height * 3) as usize {
        return Err("RGB buffer does not match PNG size".into());
    }
    let mut raw = Vec::with_capacity(((width * 3 + 1) * height) as usize);
    for y in 0..height as usize {
        raw.push(0);
        let start = y * width as usize * 3;
        raw.extend_from_slice(&rgb[start..start + width as usize * 3]);
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&raw)
        .map_err(|e| format!("png compress: {e}"))?;
    let compressed = encoder
        .finish()
        .map_err(|e| format!("png compress finish: {e}"))?;
    let mut out = Vec::new();
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    write_chunk(&mut out, b"IHDR", &{
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        ihdr
    });
    write_chunk(&mut out, b"IDAT", &compressed);
    write_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = crc32_update(0xffff_ffff, kind);
    crc = crc32_update(crc, data) ^ 0xffff_ffff;
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                0xedb8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// Quantize an uploaded map to high-contrast B/W PNG at a bounded size.
pub fn quantize_map_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let (w, h, luma) = decode_png_luma(bytes)?;
    if w == 0 || h == 0 || w > 1600 || h > 1600 {
        return Err("Route map must be a PNG up to 1600 × 1600".into());
    }
    let pixels: Vec<u8> = luma
        .into_iter()
        .map(|v| if v < 128 { 0 } else { 255 })
        .collect();
    encode_1bit_png(w, h, &pixels)
}
