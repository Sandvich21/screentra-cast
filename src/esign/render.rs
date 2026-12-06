//! Lays out a signed form as a flattened PDF: the filled form, the signature
//! block, and an audit-trail and seal page.

use super::pdf::{self, Font, Page, PAGE_H, PAGE_W};
use super::template::{display, Definition, FieldDef};
use serde_json::Value;

const M: f64 = 48.0;
const W: f64 = PAGE_W - 2.0 * M;
const BOTTOM: f64 = PAGE_H - 60.0;
const LINK_RGB: (f64, f64, f64) = (0.05, 0.3, 0.75);

pub struct AuditRow { pub label: String, pub value: String }
pub struct Event { pub at: String, pub text: String }

pub struct RenderInput<'a> {
    pub def: &'a Definition,
    pub data: &'a Value,
    pub doc_id: &'a str,
    pub revision: i64,
    pub title: &'a str,
    pub template_version: i64,
    pub signer_name: &'a str,
    pub signer_code: &'a str,
    pub signature: &'a Value,
    /// Already formatted for people, e.g. "Dec 6, 2026 5:15 PM EST".
    pub signed_at_display: &'a str,
    /// `D:YYYYMMDDHHmmSSZ`
    pub pdf_date: &'a str,
    pub consent_text: &'a str,
    pub audit: Vec<AuditRow>,
    pub events: Vec<Event>,
    pub content_sha256: &'a str,
    pub key_fingerprint: &'a str,
    pub supersedes: Option<(i64, String)>,
    /// Builder preview: sample data, no seal, marked "PREVIEW".
    pub preview: bool,
}

/// The stamp in the top-right corner.
fn badge(inp: &RenderInput) -> &'static str {
    if inp.preview { "PREVIEW – NOT SIGNED" }
    else if inp.signature.get("type").and_then(Value::as_str) == Some("none") { "SUBMITTED – NO SIGNATURE REQUIRED" }
    else { "ELECTRONICALLY SIGNED" }
}

struct Doc { pages: Vec<Page>, y: f64 }

impl Doc {
    fn page(&mut self) -> &mut Page { self.pages.last_mut().expect("page") }
    fn new_page(&mut self) { self.pages.push(Page::default()); self.y = M; }
    fn need(&mut self, h: f64) { if self.y + h > BOTTOM { self.new_page(); } }
}

fn col_widths(cols: &[&FieldDef]) -> Vec<f64> {
    let total: f64 = cols.iter().map(|c| c.width.unwrap_or(1.0).clamp(0.3, 5.0)).sum();
    cols.iter().map(|c| W * c.width.unwrap_or(1.0).clamp(0.3, 5.0) / total).collect()
}

fn is_numeric(c: &FieldDef) -> bool { matches!(c.field_type.as_str(), "number" | "integer" | "calc") }

fn signature_block(d: &mut Doc, inp: &RenderInput) {
    d.need(150.0);
    let y0 = d.y + 8.0;
    let p = d.page();
    p.text(M, y0, 11.0, Font::Bold, &pdf::fit(&inp.def.signature_label(), Font::Bold, 11.0, W));
    let bx = M;
    let by = y0 + 18.0;
    let (bw, bh) = (280.0, 80.0);
    p.stroke_rect(bx, by, bw, bh, 0.6, 0.6);
    match inp.signature.get("type").and_then(Value::as_str) {
        Some("drawn") => {
            let sw = inp.signature.get("width").and_then(Value::as_f64).unwrap_or(600.0).max(1.0);
            let sh = inp.signature.get("height").and_then(Value::as_f64).unwrap_or(200.0).max(1.0);
            let scale = ((bw - 16.0) / sw).min((bh - 12.0) / sh);
            let ox = bx + (bw - sw * scale) / 2.0;
            let oy = by + (bh - sh * scale) / 2.0;
            let paths: Vec<Vec<(f64, f64)>> = inp.signature.get("strokes").and_then(Value::as_array).map(|strokes| {
                strokes.iter().filter_map(Value::as_array).map(|pts| {
                    pts.iter().filter_map(|pt| {
                        let a = pt.as_array()?;
                        Some((ox + a.first()?.as_f64()? * scale, oy + a.get(1)?.as_f64()? * scale))
                    }).collect()
                }).collect()
            }).unwrap_or_default();
            p.strokes(&paths, 1.4);
        }
        Some("none") | None if inp.preview || inp.signature.get("type").and_then(Value::as_str) == Some("none") => {
            let text = if inp.preview { "Signature goes here" } else { "No signature required" };
            p.text_color(bx + 10.0, by + 34.0, 12.0, Font::Oblique, text, (0.45, 0.45, 0.45));
        }
        _ => {
            let text = inp.signature.get("text").and_then(Value::as_str).unwrap_or(inp.signer_name);
            let shown = pdf::fit(text, Font::Oblique, 26.0, bw - 20.0);
            p.text_color(bx + 10.0, by + 26.0, 26.0, Font::Oblique, &shown, (0.05, 0.1, 0.35));
        }
    }
    let tx = bx + bw + 16.0;
    let tw = W - bw - 16.0;
    p.text(tx, by, 10.0, Font::Bold, &pdf::fit(inp.signer_name, Font::Bold, 10.0, tw));
    let mut ty = by + 14.0;
    let none = inp.preview || inp.signature.get("type").and_then(Value::as_str) == Some("none");
    let kind = match inp.signature.get("type").and_then(Value::as_str) { Some("drawn") => "Drawn signature", Some("none") => "Submitted without a signature", _ => "Typed signature" };
    let identity = inp.signature.get("identity").and_then(Value::as_str).unwrap_or("identity confirmed by PIN");
    let lines: Vec<String> = if inp.preview {
        vec!["Preview of the form layout with sample data.".into(), "Nothing here is signed or sealed.".into()]
    } else { vec![
        format!("Employee code: {}", inp.signer_code),
        format!("{}: {}", if none { "Submitted" } else { "Signed" }, inp.signed_at_display),
        format!("{kind}, {identity}"),
        if none { "Sealed by the server; see the audit trail page.".to_string() } else { "Electronically signed; see the audit trail page.".to_string() },
    ] };
    for line in lines {
        for l in pdf::wrap(&line, Font::Regular, 8.5, tw) {
            p.text(tx, ty, 8.5, Font::Regular, &l);
            ty += 11.0;
        }
    }
    d.y = by + bh + 14.0;
}

fn section_table(d: &mut Doc, label: &str, cols: &[&FieldDef], rows: &[Value]) {
    let widths = col_widths(cols);
    let header_h = 16.0;
    let row_h = 15.0;
    d.need(header_h + row_h * 2.0 + 20.0);
    let y = d.y;
    d.page().text(M, y, 11.0, Font::Bold, label);
    d.y += 18.0;
    let draw_header = |d: &mut Doc| {
        let y = d.y;
        let p = d.page();
        p.fill_rect(M, y, W, header_h, 0.9);
        let mut x = M;
        for (c, w) in cols.iter().zip(&widths) {
            let t = pdf::fit(&c.label, Font::Bold, 8.0, w - 6.0);
            if is_numeric(c) { p.text_right(x + w - 3.0, y + 4.0, 8.0, Font::Bold, &t); } else { p.text(x + 3.0, y + 4.0, 8.0, Font::Bold, &t); }
            x += w;
        }
        d.y += header_h;
    };
    draw_header(d);
    if rows.is_empty() {
        let y = d.y;
        d.page().text(M + 3.0, y + 3.0, 8.5, Font::Oblique, "No rows");
        d.y += row_h;
    }
    for (i, r) in rows.iter().enumerate() {
        if d.y + row_h > BOTTOM {
            d.new_page();
            draw_header(d);
        }
        let y = d.y;
        let p = d.page();
        if i % 2 == 1 { p.fill_rect(M, y, W, row_h, 0.97); }
        let mut x = M;
        for (c, w) in cols.iter().zip(&widths) {
            let v = r.get(&c.key).cloned().unwrap_or(Value::Null);
            let s = display(&v, c.format.as_deref());
            if c.field_type == "link" && !s.is_empty() {
                let shown = pdf::fit(s.trim_start_matches("https://").trim_start_matches("http://"), Font::Regular, 8.0, w - 6.0);
                p.text_color(x + 3.0, y + 4.0, 8.0, Font::Regular, &shown, LINK_RGB);
                let tw = pdf::text_width(&shown, Font::Regular, 8.0);
                p.line(x + 3.0, y + 12.5, x + 3.0 + tw, y + 12.5, 0.4, 0.5);
                p.link(x + 2.0, y + 1.0, tw + 2.0, row_h - 2.0, &s);
            } else if is_numeric(c) {
                p.text_right(x + w - 3.0, y + 4.0, 8.5, Font::Regular, &pdf::fit(&s, Font::Regular, 8.5, w - 6.0));
            } else {
                p.text(x + 3.0, y + 4.0, 8.5, Font::Regular, &pdf::fit(&s, Font::Regular, 8.5, w - 6.0));
            }
            x += w;
        }
        p.line(M, y + row_h, M + W, y + row_h, 0.3, 0.85);
        d.y += row_h;
    }
    d.y += 8.0;
}

fn kv_rows(d: &mut Doc, rows: &[(String, String)], label_w: f64, size: f64) {
    for (k, v) in rows {
        let lines = pdf::wrap(v, Font::Regular, size, W - label_w);
        d.need(lines.len() as f64 * (size + 3.0) + 4.0);
        let y = d.y;
        let p = d.page();
        p.text(M, y, size, Font::Bold, &pdf::fit(k, Font::Bold, size, label_w - 8.0));
        for (i, l) in lines.iter().enumerate() {
            p.text(M + label_w, y + i as f64 * (size + 3.0), size, Font::Regular, l);
        }
        d.y += lines.len().max(1) as f64 * (size + 3.0) + 3.0;
    }
}

pub fn render(inp: &RenderInput) -> Vec<u8> {
    let mut d = Doc { pages: vec![Page::default()], y: M };
    let def = inp.def;
    let fields = inp.data.get("fields").cloned().unwrap_or(Value::Null);
    // Title block
    {
        let p = d.page();
        let mut size = 18.0;
        while size > 12.0 && pdf::text_width(inp.title, Font::Bold, size) > W - 120.0 { size -= 0.5; }
        p.text(M, M + (18.0 - size) / 2.0, size, Font::Bold, &pdf::fit(inp.title, Font::Bold, size, W - 120.0));
        p.text_right(M + W, M + 2.0, 8.5, Font::Bold, badge(inp));
        p.text(M, M + 24.0, 9.0, Font::Regular, &format!("{} v{}  ·  Document {}  ·  Revision {}", def.name, inp.template_version, inp.doc_id, inp.revision));
        p.line(M, M + 40.0, M + W, M + 40.0, 0.8, 0.3);
    }
    d.y = M + 50.0;
    if let Some((prev, reason)) = &inp.supersedes {
        let lines = pdf::wrap(&format!("This revision replaces revision {prev}. Reason: {reason}"), Font::Regular, 8.5, W - 12.0);
        let h = lines.len() as f64 * 11.0 + 8.0;
        let y = d.y;
        d.page().fill_rect(M, y, W, h, 0.94);
        for (i, l) in lines.iter().enumerate() { d.page().text(M + 6.0, y + 5.0 + i as f64 * 11.0, 8.5, Font::Regular, l); }
        d.y += h + 8.0;
    }
    // Header fields
    let mut header: Vec<(String, String)> = vec![("Signed by".into(), format!("{} ({})", inp.signer_name, inp.signer_code))];
    for f in def.fields.iter().filter(|f| f.field_type != "signature") {
        let s = display(fields.get(&f.key).unwrap_or(&Value::Null), f.format.as_deref());
        header.push((f.label.clone(), if s.is_empty() { "—".into() } else { s }));
    }
    kv_rows(&mut d, &header, 140.0, 9.5);
    d.y += 8.0;
    // Sections
    for s in &def.sections {
        let rows: Vec<Value> = inp.data.pointer(&format!("/sections/{}", s.key)).and_then(Value::as_array).cloned().unwrap_or_default();
        let cols: Vec<&FieldDef> = s.columns.iter().collect();
        section_table(&mut d, &s.label, &cols, &rows);
        for g in &s.group_totals {
            let groups: Vec<Value> = inp.data.pointer(&format!("/groups/{}", g.key)).and_then(Value::as_array).cloned().unwrap_or_default();
            if groups.is_empty() { continue; }
            let group_label = s.columns.iter().find(|c| c.key == g.group_by).map(|c| c.label.clone()).unwrap_or_default();
            let sum_label = s.columns.iter().find(|c| c.key == g.sum).map(|c| c.label.clone()).unwrap_or_default();
            let gdef_a = FieldDef { key: "group".into(), label: group_label, field_type: "text".into(), width: Some(1.0), ..Default::default() };
            let gdef_b = FieldDef { key: "value".into(), label: sum_label, field_type: "calc".into(), format: g.format.clone(), width: Some(1.0), ..Default::default() };
            section_table(&mut d, &g.label, &[&gdef_a, &gdef_b], &groups);
        }
    }
    // Totals, right-aligned
    if !def.totals.is_empty() {
        d.need(def.totals.len() as f64 * 16.0 + 10.0);
        for t in &def.totals {
            let y = d.y;
            let s = display(fields.get(&t.key).unwrap_or(&Value::Null), t.format.as_deref());
            let p = d.page();
            p.text_right(M + W - 110.0, y, 10.0, Font::Bold, &t.label);
            p.text_right(M + W, y, 10.0, Font::Bold, &s);
            d.y += 16.0;
        }
        d.y += 6.0;
    }
    signature_block(&mut d, inp);
    // Audit trail page
    d.new_page();
    {
        let p = d.page();
        p.text(M, M, 16.0, Font::Bold, "Audit trail and seal");
        p.text(M, M + 22.0, 9.0, Font::Regular, &format!("Document {}  ·  Revision {}", inp.doc_id, inp.revision));
        p.line(M, M + 36.0, M + W, M + 36.0, 0.8, 0.3);
    }
    d.y = M + 46.0;
    let audit: Vec<(String, String)> = inp.audit.iter().map(|r| (r.label.clone(), r.value.clone())).collect();
    kv_rows(&mut d, &audit, 130.0, 9.0);
    d.y += 8.0;
    d.need(30.0);
    let y = d.y;
    d.page().text(M, y, 11.0, Font::Bold, "Events");
    d.y += 16.0;
    let events: Vec<(String, String)> = inp.events.iter().map(|e| (e.at.clone(), e.text.clone())).collect();
    kv_rows(&mut d, &events, 150.0, 8.5);
    d.y += 8.0;
    d.need(40.0);
    let y = d.y;
    d.page().text(M, y, 11.0, Font::Bold, "Consent the signer accepted");
    d.y += 16.0;
    for l in pdf::wrap(inp.consent_text, Font::Oblique, 9.0, W) {
        d.need(12.0);
        let y = d.y;
        d.page().text(M, y, 9.0, Font::Oblique, &l);
        d.y += 12.0;
    }
    d.y += 10.0;
    d.need(90.0);
    let y = d.y;
    {
        let p = d.page();
        p.stroke_rect(M, y, W, 84.0, 0.6, 0.5);
        p.text(M + 8.0, y + 8.0, 10.0, Font::Bold, "Tamper-evident seal");
        p.text(M + 8.0, y + 24.0, 8.0, Font::Regular, "Content SHA-256:");
        p.text(M + 90.0, y + 24.0, 8.0, Font::Regular, inp.content_sha256);
        p.text(M + 8.0, y + 37.0, 8.0, Font::Regular, &format!("Server key (Ed25519): {}", inp.key_fingerprint));
        for (i, l) in pdf::wrap("The server stores the SHA-256 of this exact PDF file and an Ed25519 signature over both hashes. Any change to the file, including re-saving it, makes verification fail. Check it under E-Signatures > Verify.", Font::Regular, 8.0, W - 16.0).iter().enumerate() {
            p.text(M + 8.0, y + 52.0 + i as f64 * 10.0, 8.0, Font::Regular, l);
        }
    }
    // Footers
    let total = d.pages.len();
    let short = &inp.content_sha256[..inp.content_sha256.len().min(16)];
    for (i, p) in d.pages.iter_mut().enumerate() {
        p.line(M, PAGE_H - 40.0, M + W, PAGE_H - 40.0, 0.4, 0.7);
        p.text(M, PAGE_H - 34.0, 7.5, Font::Regular, &format!("{} · rev {} · seal {}…", inp.doc_id, inp.revision, short));
        p.text_right(M + W, PAGE_H - 34.0, 7.5, Font::Regular, &format!("Page {} of {}", i + 1, total));
    }
    pdf::write(&d.pages, &pdf::DocInfo { title: inp.title, subject: &format!("{} revision {}", inp.doc_id, inp.revision), date: inp.pdf_date })
}
