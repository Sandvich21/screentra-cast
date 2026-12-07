//! Minimal, dependency-free PDF 1.4 writer for sealed e-sign documents.
//!
//! Only what the add-on needs: Letter pages, the base-14 Helvetica fonts
//! (WinAnsi), text, lines, filled rectangles, vector signature strokes and
//! URI link annotations. Output has no form fields, no JavaScript and no
//! embedded files, so every document is flattened by construction. Output is
//! deterministic for the same input (fixed dates, no random IDs), which keeps
//! the stored SHA-256 meaningful.

use super::widths::{HELVETICA_BOLD_WIDTHS, HELVETICA_WIDTHS};
use std::fmt::Write as _;

pub const PAGE_W: f64 = 612.0;
pub const PAGE_H: f64 = 792.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Font { Regular, Bold, Oblique }

impl Font {
    fn res(self) -> &'static str { match self { Font::Regular => "F1", Font::Bold => "F2", Font::Oblique => "F3" } }
}

/// Map a char to a WinAnsi byte; unsupported characters become '?'.
pub fn win_ansi(c: char) -> u8 {
    let u = c as u32;
    match u {
        0x20..=0x7e => u as u8,
        0xa0..=0xff => u as u8,
        0x20ac => 0x80, 0x201a => 0x82, 0x0192 => 0x83, 0x201e => 0x84, 0x2026 => 0x85, 0x2020 => 0x86, 0x2021 => 0x87,
        0x02c6 => 0x88, 0x2030 => 0x89, 0x0160 => 0x8a, 0x2039 => 0x8b, 0x0152 => 0x8c, 0x017d => 0x8e, 0x2018 => 0x91,
        0x2019 => 0x92, 0x201c => 0x93, 0x201d => 0x94, 0x2022 => 0x95, 0x2013 => 0x96, 0x2014 => 0x97, 0x02dc => 0x98,
        0x2122 => 0x99, 0x0161 => 0x9a, 0x203a => 0x9b, 0x0153 => 0x9c, 0x017e => 0x9e, 0x0178 => 0x9f,
        0x09 => b' ',
        _ => b'?',
    }
}

pub fn text_width(s: &str, font: Font, size: f64) -> f64 {
    let table = if font == Font::Bold { &HELVETICA_BOLD_WIDTHS } else { &HELVETICA_WIDTHS };
    let units: u32 = s.chars().map(|c| {
        let b = win_ansi(c);
        if (32..=126).contains(&b) { table[(b - 32) as usize] as u32 } else { 556 }
    }).sum();
    units as f64 * size / 1000.0
}

/// Cut text to fit `max_w`, adding an ellipsis when it was shortened.
pub fn fit(s: &str, font: Font, size: f64, max_w: f64) -> String {
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if text_width(&s, font, size) <= max_w {
        return s;
    }
    let mut out = String::new();
    for c in s.chars() {
        let mut probe = out.clone();
        probe.push(c);
        probe.push('…');
        if text_width(&probe, font, size) > max_w { break; }
        out.push(c);
    }
    out.push('…');
    out
}

/// Greedy word wrap; very long words are broken.
pub fn wrap(s: &str, font: Font, size: f64, max_w: f64) -> Vec<String> {
    let mut lines = Vec::new();
    for para in s.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if text_width(&candidate, font, size) <= max_w {
                line = candidate;
                continue;
            }
            if !line.is_empty() { lines.push(std::mem::take(&mut line)); }
            let mut chunk = String::new();
            for c in word.chars() {
                let mut probe = chunk.clone();
                probe.push(c);
                if text_width(&probe, font, size) > max_w && !chunk.is_empty() {
                    lines.push(std::mem::take(&mut chunk));
                }
                chunk.push(c);
            }
            line = chunk;
        }
        lines.push(line);
    }
    lines
}

/// Document-information strings (Title, Subject) are text strings, not
/// content-stream strings, so they use UTF-16BE with a byte-order mark.
fn pdf_text_string(s: &str) -> String {
    let mut out = String::from("<FEFF");
    for u in s.encode_utf16() { let _ = write!(out, "{u:04X}"); }
    out.push('>');
    out
}

fn pdf_string(s: &str) -> String {
    let mut out = String::from("(");
    for c in s.chars() {
        let b = win_ansi(c);
        match b {
            b'(' | b')' | b'\\' => { out.push('\\'); out.push(b as char); }
            0x20..=0x7e => out.push(b as char),
            _ => { let _ = write!(out, "\\{:03o}", b); }
        }
    }
    out.push(')');
    out
}

fn n(v: f64) -> String {
    let r = (v * 100.0).round() / 100.0;
    if r.fract() == 0.0 { format!("{}", r as i64) } else { format!("{r:.2}").trim_end_matches('0').to_string() }
}

/// URI annotation on a page. `rect` is in PDF user space (origin bottom-left).
#[derive(Clone, Debug)]
pub struct Link { pub rect: [f64; 4], pub uri: String }

/// One page. Coordinates passed to the drawing helpers use a top-left origin
/// (y grows downward) and are flipped when written.
#[derive(Clone, Debug, Default)]
pub struct Page { pub ops: String, pub links: Vec<Link> }

impl Page {
    pub fn text(&mut self, x: f64, y_top: f64, size: f64, font: Font, s: &str) {
        let y = PAGE_H - y_top - size * 0.8;
        let _ = writeln!(self.ops, "BT /{} {} Tf {} {} Td {} Tj ET", font.res(), n(size), n(x), n(y), pdf_string(s));
    }
    pub fn text_color(&mut self, x: f64, y_top: f64, size: f64, font: Font, s: &str, rgb: (f64, f64, f64)) {
        let _ = writeln!(self.ops, "{} {} {} rg", n(rgb.0), n(rgb.1), n(rgb.2));
        self.text(x, y_top, size, font, s);
        self.ops.push_str("0 0 0 rg\n");
    }
    pub fn text_right(&mut self, x_right: f64, y_top: f64, size: f64, font: Font, s: &str) {
        let w = text_width(s, font, size);
        self.text(x_right - w, y_top, size, font, s);
    }
    pub fn line(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, width: f64, gray: f64) {
        let _ = writeln!(self.ops, "{} G {} w {} {} m {} {} l S 0 G", n(gray), n(width), n(x1), n(PAGE_H - y1), n(x2), n(PAGE_H - y2));
    }
    pub fn fill_rect(&mut self, x: f64, y_top: f64, w: f64, h: f64, gray: f64) {
        let _ = writeln!(self.ops, "{} g {} {} {} {} re f 0 g", n(gray), n(x), n(PAGE_H - y_top - h), n(w), n(h));
    }
    pub fn stroke_rect(&mut self, x: f64, y_top: f64, w: f64, h: f64, width: f64, gray: f64) {
        let _ = writeln!(self.ops, "{} G {} w {} {} {} {} re S 0 G", n(gray), n(width), n(x), n(PAGE_H - y_top - h), n(w), n(h));
    }
    /// Polylines in page space (top-left origin), drawn with round joins.
    pub fn strokes(&mut self, paths: &[Vec<(f64, f64)>], width: f64) {
        let _ = writeln!(self.ops, "q 0.05 0.1 0.35 RG {} w 1 J 1 j", n(width));
        for p in paths {
            let Some(first) = p.first() else { continue };
            let _ = write!(self.ops, "{} {} m ", n(first.0), n(PAGE_H - first.1));
            if p.len() == 1 {
                let _ = write!(self.ops, "{} {} l ", n(first.0 + 0.4), n(PAGE_H - first.1));
            }
            for pt in &p[1..] {
                let _ = write!(self.ops, "{} {} l ", n(pt.0), n(PAGE_H - pt.1));
            }
            self.ops.push_str("S\n");
        }
        self.ops.push_str("Q\n");
    }
    pub fn link(&mut self, x: f64, y_top: f64, w: f64, h: f64, uri: &str) {
        self.links.push(Link { rect: [x, PAGE_H - y_top - h, x + w, PAGE_H - y_top], uri: uri.to_string() });
    }
    /// A diagonal "TEST – NOT VALID" stamp, drawn last so it sits on top of the form.
    pub fn test_watermark(&mut self) {
        let text = pdf_string("TEST – NOT VALID");
        let (c, s) = (0.55_f64.cos(), 0.55_f64.sin());
        for (cx, cy) in [(90.0, 220.0), (200.0, 470.0), (80.0, 700.0)] {
            let _ = writeln!(self.ops, "q 0.93 0.62 0.28 rg {} {} {} {} {} {} cm BT /F2 36 Tf 0 0 Td {text} Tj ET Q", n(c), n(s), n(-s), n(c), n(cx), n(PAGE_H - cy));
        }
    }
}

pub struct DocInfo<'a> {
    pub title: &'a str,
    pub subject: &'a str,
    /// `D:YYYYMMDDHHmmSSZ`
    pub date: &'a str,
}

/// Serialize pages into a complete PDF file.
pub fn write(pages: &[Page], info: &DocInfo) -> Vec<u8> {
    let mut objs: Vec<String> = Vec::new(); // index 0 = object 1
    // 1 catalog, 2 pages, 3-5 fonts, 6 info; then per page: page, content, annots...
    objs.push("<< /Type /Catalog /Pages 2 0 R >>".into());
    objs.push(String::new()); // pages, filled later
    for (base, _) in [("Helvetica", 0), ("Helvetica-Bold", 1), ("Helvetica-Oblique", 2)] {
        objs.push(format!("<< /Type /Font /Subtype /Type1 /BaseFont /{base} /Encoding /WinAnsiEncoding >>"));
    }
    objs.push(format!(
        "<< /Title {} /Subject {} /Producer (Screentra Cast e-sign) /Creator (Screentra Cast) /CreationDate ({}) /ModDate ({}) >>",
        pdf_text_string(info.title), pdf_text_string(info.subject), info.date, info.date
    ));
    let mut kids = Vec::new();
    for page in pages {
        let page_id = objs.len() + 1;
        let content_id = page_id + 1;
        let annot_ids: Vec<usize> = (0..page.links.len()).map(|i| content_id + 1 + i).collect();
        kids.push(format!("{page_id} 0 R"));
        let annots = if annot_ids.is_empty() { String::new() } else { format!(" /Annots [{}]", annot_ids.iter().map(|i| format!("{i} 0 R")).collect::<Vec<_>>().join(" ")) };
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R >> >> /Contents {content_id} 0 R{annots} >>",
            n(PAGE_W), n(PAGE_H)
        ));
        objs.push(format!("<< /Length {} >>\nstream\n{}endstream", page.ops.len(), page.ops));
        for l in &page.links {
            objs.push(format!(
                "<< /Type /Annot /Subtype /Link /Rect [{} {} {} {}] /Border [0 0 0] /A << /Type /Action /S /URI /URI {} >> >>",
                n(l.rect[0]), n(l.rect[1]), n(l.rect[2]), n(l.rect[3]), pdf_string(&l.uri)
            ));
        }
    }
    objs[1] = format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len());
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o.as_bytes());
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let mut tail = format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
    for off in offsets {
        let _ = write!(tail, "{off:010} 00000 n \n");
    }
    let _ = write!(tail, "trailer\n<< /Size {} /Root 1 0 R /Info 6 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1);
    out.extend_from_slice(tail.as_bytes());
    out
}
