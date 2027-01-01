//! PDF renderer for page and sheet labels.
//!
//! QL jobs stay on the 1-bit PNG path. This module draws one label cell,
//! places it on Letter or A4, and writes a PDF. Preview can return the same
//! layout as a PNG raster.

use super::catalog::{self, mm_to_dots};
use super::render::{self, RenderRequest};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use image::{ImageBuffer, Rgb};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Write;


#[derive(Clone, Debug)]
pub struct OfficeRenderOpts {
    /// `None` means no printer is chosen: preview page/sheet sizes in color
    /// when the paper allows it.
    pub color_supported: Option<bool>,
    pub start_index: i64,
    pub copies: i64,
}

impl Default for OfficeRenderOpts {
    fn default() -> Self {
        Self { color_supported: None, start_index: 0, copies: 1 }
    }
}

pub fn office_prints_color(paper_color: &str, printer_color_supported: Option<bool>) -> bool {
    if !catalog::prints_color(paper_color) {
        return false;
    }
    printer_color_supported.unwrap_or(true)
}

pub struct OfficePage {
    pub width_px: u32,
    pub height_px: u32,
    pub rgb: Vec<u8>,
    pub page_width_mm: f64,
    pub page_length_mm: f64,
}

pub fn render_office_pages(
    size: &Value,
    req: &RenderRequest<'_>,
    opts: &OfficeRenderOpts,
) -> Result<Vec<OfficePage>, String> {
    let kind = size["kind"].as_str().unwrap_or("");
    if !catalog::is_office_size_kind(kind) {
        return Err("office PDF render needs a page or sheet size".into());
    }
    let color = office_prints_color(size["color"].as_str().unwrap_or(""), opts.color_supported);
    let (cell_w, cell_h, cell) = render::render_label_office_rgb(req, color)?;
    let page_width_mm = size["page_width_mm"].as_f64().or_else(|| size["width_mm"].as_f64()).unwrap_or(215.9);
    let page_length_mm = size["page_length_mm"].as_f64().or_else(|| size["length_mm"].as_f64()).unwrap_or(279.4);
    let page_w = mm_to_dots(page_width_mm).max(1) as u32;
    let page_h = mm_to_dots(page_length_mm).max(1) as u32;
    if kind == "page" {
        let mut page = blank_page(page_w, page_h);
        let x = size["margin_left"].as_i64().unwrap_or(0) as i32;
        let y = size["margin_top"].as_i64().unwrap_or(0) as i32;
        blit_rgb(&mut page, page_w, page_h, x, y, cell_w, cell_h, &cell);
        return Ok(vec![OfficePage { width_px: page_w, height_px: page_h, rgb: page, page_width_mm, page_length_mm }]);
    }
    let rows = size["sheet_rows"].as_i64().unwrap_or(1).max(1);
    let cols = size["sheet_columns"].as_i64().unwrap_or(1).max(1);
    let capacity = rows * cols;
    let pitch_x = size["pitch_x_mm"].as_f64().unwrap_or(size["width_mm"].as_f64().unwrap_or(0.0));
    let pitch_y = size["pitch_y_mm"].as_f64().unwrap_or(size["length_mm"].as_f64().unwrap_or(0.0));
    let margin_left = size["page_margin_left_mm"].as_f64().unwrap_or(0.0);
    let margin_top = size["page_margin_top_mm"].as_f64().unwrap_or(0.0);
    let inset_x = size["margin_left"].as_i64().unwrap_or(0) as i32;
    let inset_y = size["margin_top"].as_i64().unwrap_or(0) as i32;
    let copies = opts.copies.clamp(1, 5);
    let mut index = opts.start_index.max(0);
    let mut pages = Vec::new();
    let mut page = blank_page(page_w, page_h);
    let mut placed_on_page = 0;
    for _ in 0..copies {
        if index >= capacity {
            pages.push(OfficePage { width_px: page_w, height_px: page_h, rgb: page, page_width_mm, page_length_mm });
            page = blank_page(page_w, page_h);
            index = 0;
            placed_on_page = 0;
        }
        let col = index % cols;
        let row = index / cols;
        let x = mm_to_dots(margin_left + col as f64 * pitch_x) + inset_x;
        let y = mm_to_dots(margin_top + row as f64 * pitch_y) + inset_y;
        blit_rgb(&mut page, page_w, page_h, x, y, cell_w, cell_h, &cell);
        index += 1;
        placed_on_page += 1;
    }
    if placed_on_page > 0 || pages.is_empty() {
        pages.push(OfficePage { width_px: page_w, height_px: page_h, rgb: page, page_width_mm, page_length_mm });
    }
    Ok(pages)
}

pub fn pages_to_png(pages: &[OfficePage]) -> Result<Vec<u8>, String> {
    let page = pages.first().ok_or("no office page")?;
    encode_rgb_png(page.width_px, page.height_px, &page.rgb)
}

pub fn pages_to_pdf(pages: &[OfficePage], color: bool) -> Result<Vec<u8>, String> {
    if pages.is_empty() {
        return Err("no office page".into());
    }
    let mut objects: Vec<Vec<u8>> = Vec::new();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let page_count = pages.len();
    let mut kids = String::new();
    for i in 0..page_count {
        if i > 0 { kids.push(' '); }
        kids.push_str(&format!("{} 0 R", 3 + i * 3));
    }
    objects.push(format!("<< /Type /Pages /Kids [{kids}] /Count {page_count} >>").into_bytes());
    for (i, page) in pages.iter().enumerate() {
        let page_id = 3 + i * 3;
        let image_id = page_id + 1;
        let content_id = page_id + 2;
        let width_pt = page.page_width_mm * 72.0 / 25.4;
        let height_pt = page.page_length_mm * 72.0 / 25.4;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width_pt:.2} {height_pt:.2}] /Resources << /XObject << /Im0 {image_id} 0 R >> >> /Contents {content_id} 0 R >>"
        ).into_bytes());
        let (payload, color_space) = if color {
            (deflate(&page.rgb)?, "DeviceRGB")
        } else {
            (deflate(&rgb_to_gray(&page.rgb))?, "DeviceGray")
        };
        let mut image = format!(
            "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /{color_space} /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            page.width_px, page.height_px, payload.len()
        ).into_bytes();
        image.extend_from_slice(&payload);
        image.extend_from_slice(b"\nendstream");
        objects.push(image);
        let content = format!("q {width_pt:.2} 0 0 {height_pt:.2} 0 0 cm /Im0 Do Q\n");
        objects.push(format!("<< /Length {} >>\nstream\n{content}endstream", content.len()).into_bytes());
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    for (i, obj) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(obj);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    Ok(out)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn blank_page(width: u32, height: u32) -> Vec<u8> {
    vec![255u8; (width * height * 3) as usize]
}

fn blit_rgb(dst: &mut [u8], dw: u32, dh: u32, x: i32, y: i32, sw: u32, sh: u32, src: &[u8]) {
    for sy in 0..sh {
        for sx in 0..sw {
            let dx = x + sx as i32;
            let dy = y + sy as i32;
            if dx < 0 || dy < 0 || dx >= dw as i32 || dy >= dh as i32 {
                continue;
            }
            let si = ((sy * sw + sx) * 3) as usize;
            let di = ((dy as u32 * dw + dx as u32) * 3) as usize;
            dst[di] = src[si];
            dst[di + 1] = src[si + 1];
            dst[di + 2] = src[si + 2];
        }
    }
}

fn rgb_to_gray(rgb: &[u8]) -> Vec<u8> {
    rgb.chunks(3).map(|p| ((p[0] as u32 * 2126 + p[1] as u32 * 7152 + p[2] as u32 * 722) / 10000) as u8).collect()
}

fn deflate(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).map_err(|e| format!("pdf compress: {e}"))?;
    encoder.finish().map_err(|e| format!("pdf compress finish: {e}"))
}

fn encode_rgb_png(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, String> {
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_raw(width, height, rgb.to_vec())
        .ok_or("office PNG size mismatch")?;
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| format!("office PNG: {e}"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printing::render::{RenderSize, RenderWidget};
    use serde_json::json;
    use std::collections::HashMap;

    fn sample_req<'a>(size: RenderSize, widgets: &'a [RenderWidget], values: &'a HashMap<String, String>, builtins: &'a HashMap<String, String>, images: &'a HashMap<String, Vec<u8>>) -> RenderRequest<'a> {
        RenderRequest { size, widgets, values, builtins, images }
    }

    fn letter_size() -> Value {
        json!({
            "kind": "page", "color": "color", "width_mm": 215.9, "length_mm": 279.4,
            "page_width_mm": 215.9, "page_length_mm": 279.4,
            "printable_w": 2408, "printable_l": 3158,
            "margin_top": 71, "margin_left": 71
        })
    }

    fn a4_size() -> Value {
        json!({
            "kind": "page", "color": "color", "width_mm": 210.0, "length_mm": 297.0,
            "page_width_mm": 210.0, "page_length_mm": 297.0,
            "printable_w": 2338, "printable_l": 3366,
            "margin_top": 71, "margin_left": 71
        })
    }

    fn sheet_size() -> Value {
        json!({
            "kind": "sheet", "color": "color", "width_mm": 66.675, "length_mm": 25.4,
            "page_width_mm": 215.9, "page_length_mm": 279.4,
            "printable_w": 752, "printable_l": 264,
            "margin_top": 18, "margin_left": 18,
            "sheet_rows": 10, "sheet_columns": 3,
            "pitch_x_mm": 69.85, "pitch_y_mm": 25.4,
            "page_margin_top_mm": 12.7, "page_margin_left_mm": 4.7625
        })
    }

    fn title_widget(color: &str) -> RenderWidget {
        RenderWidget {
            id: "title".into(), widget_type: "text".into(),
            x: 8.0, y: 20.0, w: 84.0, h: 40.0, z: 1,
            props: json!({"text":"VISITOR","font_size":28,"align":"center","bold":true,"color": color}),
        }
    }

    #[test]
    fn color_rule_uses_paper_and_printer_stub() {
        assert!(office_prints_color("color", None));
        assert!(office_prints_color("color", Some(true)));
        assert!(!office_prints_color("color", Some(false)));
        assert!(!office_prints_color("black", None));
        assert!(!office_prints_color("black_red", Some(true)));
    }

    #[test]
    fn letter_and_a4_pdfs_use_physical_page_size() {
        let widgets = [title_widget("#000000")];
        let values = HashMap::new();
        let builtins = HashMap::new();
        let images = HashMap::new();
        let letter = letter_size();
        let req = sample_req(
            RenderSize { printable_w: 2408, printable_l: 3158, kind: "page".into(), rotation: 0 },
            &widgets, &values, &builtins, &images,
        );
        let pages = render_office_pages(&letter, &req, &OfficeRenderOpts::default()).unwrap();
        let pdf = pages_to_pdf(&pages, true).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4"));
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/MediaBox [0 0 612.00 792.00]"), "{text}");
        let a4 = a4_size();
        let req = sample_req(
            RenderSize { printable_w: 2338, printable_l: 3366, kind: "page".into(), rotation: 0 },
            &widgets, &values, &builtins, &images,
        );
        let pages = render_office_pages(&a4, &req, &OfficeRenderOpts::default()).unwrap();
        let pdf = pages_to_pdf(&pages, true).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/MediaBox [0 0 595.28 841.89]"), "{text}");
    }

    #[test]
    fn sheet_start_index_moves_the_label_cell() {
        let widgets = [title_widget("#000000")];
        let values = HashMap::new();
        let builtins = HashMap::new();
        let images = HashMap::new();
        let size = sheet_size();
        let req = sample_req(
            RenderSize { printable_w: 752, printable_l: 264, kind: "sheet".into(), rotation: 0 },
            &widgets, &values, &builtins, &images,
        );
        let first = render_office_pages(&size, &req, &OfficeRenderOpts { start_index: 0, copies: 1, color_supported: None }).unwrap();
        let offset = render_office_pages(&size, &req, &OfficeRenderOpts { start_index: 4, copies: 1, color_supported: None }).unwrap();
        let first_png = pages_to_png(&first).unwrap();
        let offset_png = pages_to_png(&offset).unwrap();
        assert_ne!(sha256_hex(&first_png), sha256_hex(&offset_png));
        assert_eq!(first[0].width_px, mm_to_dots(215.9) as u32);
        assert_eq!(first[0].height_px, mm_to_dots(279.4) as u32);
        let pdf = pages_to_pdf(&first, true).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
    }

    #[test]
    fn color_and_greyscale_pdfs_differ_for_a_red_label() {
        let widgets = [title_widget("#cc0000")];
        let values = HashMap::new();
        let builtins = HashMap::new();
        let images = HashMap::new();
        let size = letter_size();
        let req = sample_req(
            RenderSize { printable_w: 2408, printable_l: 3158, kind: "page".into(), rotation: 0 },
            &widgets, &values, &builtins, &images,
        );
        let color_pages = render_office_pages(&size, &req, &OfficeRenderOpts { color_supported: Some(true), ..OfficeRenderOpts::default() }).unwrap();
        let mono_pages = render_office_pages(&size, &req, &OfficeRenderOpts { color_supported: Some(false), ..OfficeRenderOpts::default() }).unwrap();
        assert!(color_pages[0].rgb.chunks(3).any(|p| p[0] > 150 && p[1] < 40 && p[2] < 40));
        assert!(mono_pages[0].rgb.chunks(3).all(|p| p[0] == p[1] && p[1] == p[2]));
        let color_pdf = pages_to_pdf(&color_pages, true).unwrap();
        let mono_pdf = pages_to_pdf(&mono_pages, false).unwrap();
        assert!(String::from_utf8_lossy(&color_pdf).contains("/DeviceRGB"));
        assert!(String::from_utf8_lossy(&mono_pdf).contains("/DeviceGray"));
        assert_ne!(sha256_hex(&color_pdf), sha256_hex(&mono_pdf));
    }
}
