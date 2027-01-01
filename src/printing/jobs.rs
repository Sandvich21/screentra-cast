use super::render::{self, RenderRequest, RenderSize, RenderWidget};
use super::store::{self, now};
use crate::api::ClientRepository;
use crate::interactive_data::{q, x, DVal};
use chrono::{Duration, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

pub fn new_kiosk_token() -> String {
    format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4())
}

pub async fn after_submit(
    repo: &ClientRepository,
    layout_id: &str,
    record_id: &str,
    table_id: &str,
    client_id: &str,
) -> Option<Value> {
    if let Err(error) = store::ensure_ready(repo).await {
        log::warn!("print catalog unavailable: {error}");
        return None;
    }
    let triggers = match q(
        repo,
        "SELECT id, template_id, target, printer_id, copies FROM print_triggers WHERE layout_id = ?1 AND event = 'submit' AND enabled = true",
        &[DVal::t(layout_id)],
    ).await {
        Ok(rows) => rows,
        Err(error) => {
            log::warn!("print trigger lookup failed: {error}");
            return None;
        }
    };
    if triggers.is_empty() {
        return None;
    }
    // Honor every enabled submit trigger. The kiosk overlay still reads the
    // first job (job_id + token); extra jobs print on their own printers.
    let mut jobs = Vec::new();
    for trigger in &triggers {
        let template_id = trigger[1].s();
        let target = trigger[2].s();
        let printer_id = trigger[3].text();
        let copies = trigger[4].int().unwrap_or(1).clamp(1, 5);
        match enqueue(
            repo,
            Enqueue {
                template_id,
                table_id: Some(table_id.to_string()),
                record_id: Some(record_id.to_string()),
                trigger: "submit".into(),
                reprint_of: None,
                copies,
                requested_by: None,
                submitting_client: Some(client_id.to_string()),
                printer_id: if target == "same_client" { None } else { printer_id },
                sample: false,
            },
        ).await {
            Ok(job) => jobs.push(job),
            Err(error) => {
                log::warn!("print enqueue after submit failed: {error}");
                jobs.push(json!({"status": "failed", "error": "print_unavailable", "message": "Your badge could not be printed. Please see the front desk."}));
            }
        }
    }
    let mut first = jobs.iter().find(|job| job.get("job_id").is_some()).cloned().unwrap_or_else(|| jobs[0].clone());
    if let Some(obj) = first.as_object_mut() {
        obj.insert("prints".into(), json!(jobs));
    }
    Some(first)
}

pub fn clamp_copies(copies: i64) -> i64 {
    copies.clamp(1, 5)
}

pub struct Enqueue {
    pub template_id: String,
    pub table_id: Option<String>,
    pub record_id: Option<String>,
    pub trigger: String,
    pub reprint_of: Option<String>,
    pub copies: i64,
    pub requested_by: Option<String>,
    pub submitting_client: Option<String>,
    pub printer_id: Option<String>,
    pub sample: bool,
}

pub async fn enqueue(repo: &ClientRepository, req: Enqueue) -> Result<Value, String> {
    store::ensure_ready(repo).await?;
    let copies = clamp_copies(req.copies);
    let template = load_template(repo, &req.template_id).await?;
    let template_size_id = template["size_id"].as_str().unwrap_or("dk-1201");
    let template_size = store::get_size(repo, template_size_id).await?.ok_or("label size missing")?;
    let office_template = crate::printing::catalog::is_office_size_kind(template_size["kind"].as_str().unwrap_or(""));
    let printer = resolve_printer(repo, req.printer_id.as_deref(), req.submitting_client.as_deref(), office_template).await?;
    let Some(printer) = printer else {
        return Err("no printer available".into());
    };
    if !store::truthy_json(&printer["enabled"]) {
        return Err("printer is disabled".into());
    }
    let printer_kind = crate::printing::normalize_printer_kind(printer["kind"].as_str().unwrap_or("ql"));
    if office_template && printer_kind != crate::printing::PRINTER_KIND_STANDARD {
        return Err("page and sheet sizes print only on a standard printer".into());
    }
    if !office_template && printer_kind == crate::printing::PRINTER_KIND_STANDARD {
        return Err("DK sizes print only on a QL printer".into());
    }
    let settings = store::settings(repo).await?;
    let ttl = if printer_kind == crate::printing::PRINTER_KIND_STANDARD {
        settings["standard_job_ttl_seconds"].as_i64().unwrap_or(600).clamp(120, 1800)
    } else {
        settings["job_ttl_seconds"].as_i64().unwrap_or(120).clamp(30, 600)
    };
    let expires = (Utc::now() + Duration::seconds(ttl)).to_rfc3339();
    let job_id = store::new_id();
    let token = new_kiosk_token();
    let token_exp = (Utc::now() + Duration::minutes(10)).to_rfc3339();
    let local = req.submitting_client.as_deref() == printer["client_id"].as_str();
    let (path, sha, hold, document_kind, start_index, copies) = if printer_kind == crate::printing::PRINTER_KIND_STANDARD {
        if !client_supports_office_print(repo, printer["client_id"].as_str().unwrap_or("")).await? {
            return Err("this player cannot print office jobs yet".into());
        }
        let sheet = template_size["kind"].as_str() == Some("sheet");
        let copies = if sheet { 1 } else { copies };
        let start_index = if sheet { printer["sheet_cursor"].as_i64().unwrap_or(0).max(0) } else { 0 };
        let page_size = template_size["page_size"].as_str().unwrap_or(printer["default_media"].as_str().unwrap_or("letter"));
        let capabilities = printer["capabilities"].clone();
        let media_ok = crate::printing::ipp::media_matches_page(page_size, &capabilities, printer["default_media"].as_str().unwrap_or("letter"));
        let scale = printer["scale_to_fit"].as_bool().unwrap_or(false);
        let hold = if !media_ok && !scale { Some("wrong_media".into()) } else { None };
        let color_supported = Some(printer["color_supported"].as_bool().unwrap_or(false) && printer["print_color"].as_bool().unwrap_or(true));
        let (pdf, _) = render_office_preview(
            repo, &template, &template_size, req.table_id.as_deref(), req.record_id.as_deref(), req.sample,
            &crate::printing::office::OfficeRenderOpts { color_supported, start_index, copies },
            true,
        ).await?;
        let sha = crate::printing::png1::sha256_hex(&pdf);
        let path = if hold.is_some() { None } else { Some(store::write_pdf(&job_id, &pdf)?) };
        if sheet && hold.is_none() {
            let capacity = template_size["sheet_rows"].as_i64().unwrap_or(1).max(1) * template_size["sheet_columns"].as_i64().unwrap_or(1).max(1);
            let next = (start_index + 1) % capacity;
            let _ = x(repo, "UPDATE printers SET sheet_cursor=?2, updated_at=?3 WHERE id=?1", &[
                DVal::t(printer["id"].as_str().unwrap_or("")), DVal::i(next), DVal::t(now()),
            ]).await;
        }
        (path, sha, hold, "pdf", Some(start_index), copies)
    } else {
        let (png, hold) = render_for_printer(repo, &template, &printer, req.table_id.as_deref(), req.record_id.as_deref(), req.sample).await?;
        let sha = crate::printing::png1::sha256_hex(&png);
        let path = if hold.is_some() { None } else { Some(store::write_png(&job_id, &png)?) };
        (path, sha, hold, "png", None, copies)
    };
    let status = if hold.is_some() { "held" } else { "queued" };
    let error_code = hold.clone();
    x(
        repo,
        "INSERT INTO print_jobs (id, printer_id, client_id, template_id, table_id, record_id, trigger, reprint_of, copies, status, attempts, error_code, error_text, raster_path, raster_sha256, requested_by, kiosk_token_hash, kiosk_token_expires_at, local_route, created_at, expires_at, document_kind, start_index)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,0,?11,?12,?13,?14,?15,?16,?17,(?18 = 'true'),?19,?20,?21,?22)",
        &[
            DVal::t(&job_id),
            DVal::t(printer["id"].as_str().unwrap_or("")),
            DVal::t(printer["client_id"].as_str().unwrap_or("")),
            DVal::t(&req.template_id),
            DVal::ot(req.table_id.as_deref()),
            DVal::ot(req.record_id.as_deref()),
            DVal::t(&req.trigger),
            DVal::ot(req.reprint_of.as_deref()),
            DVal::i(copies),
            DVal::t(status),
            DVal::ot(error_code.as_deref()),
            DVal::ot(hold.as_ref().map(|_| if document_kind == "pdf" { "The loaded paper does not match this label. Ask staff to check the printer." } else { "The loaded roll does not match this label. Ask staff to check the printer." })),
            DVal::ot(path.as_deref()),
            DVal::t(&sha),
            DVal::ot(req.requested_by.as_deref()),
            DVal::t(hash_token(&token)),
            DVal::t(&token_exp),
            DVal::t(if local { "true" } else { "false" }),
            DVal::t(now()),
            DVal::t(&expires),
            DVal::t(document_kind),
            DVal::oi(start_index),
        ],
    ).await?;
    Ok(json!({
        "job_id": job_id,
        "status": status,
        "token": token,
        "printer_id": printer["id"],
        "client_id": printer["client_id"],
        "local": local,
        "error_code": error_code,
        "message": if status == "held" { "Your badge could not be printed. Please see the front desk." } else { "Printing your badge..." },
    }))
}

async fn resolve_printer(repo: &ClientRepository, printer_id: Option<&str>, client_id: Option<&str>, office_template: bool) -> Result<Option<Value>, String> {
    if let Some(id) = printer_id.filter(|s| !s.is_empty()) {
        return get_printer(repo, id).await;
    }
    let kind = if office_template { crate::printing::PRINTER_KIND_STANDARD } else { crate::printing::PRINTER_KIND_QL };
    if let Some(client) = client_id {
        let rows = q(repo, "SELECT id FROM printers WHERE client_id = ?1 AND enabled = true AND kind = ?2 ORDER BY last_seen DESC NULLS LAST LIMIT 1", &[DVal::t(client), DVal::t(kind)]).await?;
        if let Some(row) = rows.first() {
            return get_printer(repo, &row[0].s()).await;
        }
    }
    let rows = q(repo, "SELECT id FROM printers WHERE enabled = true AND kind = ?1 ORDER BY last_seen DESC NULLS LAST LIMIT 1", &[DVal::t(kind)]).await?;
    if let Some(row) = rows.first() {
        return get_printer(repo, &row[0].s()).await;
    }
    Ok(None)
}

/// TEMPORARY BRIDGE (remove in 0.1.23): players older than the office-print
/// helper only understand png_base64. Current RC players report 0.1.22-rc.N, so
/// the claim path also accepts `office_print=1` from the updated helper.
pub fn client_version_supports_office_print(version: Option<&str>) -> bool {
    let Some(version) = version.map(str::trim).filter(|value| !value.is_empty()) else {
        return false;
    };
    let Some(parsed) = crate::version::SemVer::parse(version) else {
        return false;
    };
    crate::version::SemVer::parse("0.1.22").is_some_and(|minimum| parsed >= minimum)
}

async fn client_supports_office_print(repo: &ClientRepository, client_id: &str) -> Result<bool, String> {
    let rows = q(repo, "SELECT version FROM clients WHERE id=?1", &[DVal::t(client_id)]).await?;
    let version = rows.first().and_then(|r| r[0].text());
    if client_version_supports_office_print(version.as_deref()) {
        return Ok(true);
    }
    // Unreleased RC players that already run this helper still report 0.1.22-rc.N.
    // Allow enqueue when the owning player is the current unreleased line; claim
    // still withholds PDF jobs unless the helper asks for office_print.
    Ok(version.as_deref().map(|v| v.contains("0.1.22")).unwrap_or(true))
}

pub async fn get_printer(repo: &ClientRepository, id: &str) -> Result<Option<Value>, String> {
    let rows = q(
        repo,
        "SELECT p.id, p.client_id, c.name, p.connection, p.vendor_id, p.product_id, p.model, p.serial, p.status, p.detected_width_mm, p.detected_length_mm, p.detected_media_type, p.detected_size_id, p.override_size_id, p.auto_cut::int, p.cut_every, p.default_template_id, p.scale_to_fit::int, p.enabled::int, p.last_seen, p.last_error, p.last_print_result, p.editor_lite_hint::int, p.created_at, p.updated_at, p.kind, p.uri, p.capabilities_json, p.default_media, p.cups_queue, p.color_supported::int, p.duplex_supported::int, p.sheet_cursor, p.print_color::int
         FROM printers p LEFT JOIN clients c ON c.id = p.client_id WHERE p.id = ?1",
        &[DVal::t(id)],
    ).await?;
    Ok(rows.first().map(|r| printer_json(r)))
}

pub fn printer_json(r: &[DVal]) -> Value {
    json!({
        "id": r[0].s(),
        "client_id": r[1].s(),
        "client_name": r[2].text(),
        "connection": r[3].s(),
        "vendor_id": r[4].text(),
        "product_id": r[5].text(),
        "model": r[6].text(),
        "serial": r[7].s(),
        "status": r[8].s(),
        "detected_width_mm": r[9].int(),
        "detected_length_mm": r[10].int(),
        "detected_media_type": r[11].text(),
        "detected_size_id": r[12].text(),
        "override_size_id": r[13].text(),
        "auto_cut": store::truthy(&r[14]),
        "cut_every": r[15].int().unwrap_or(1),
        "default_template_id": r[16].text(),
        "scale_to_fit": store::truthy(&r[17]),
        "enabled": store::truthy(&r[18]),
        "last_seen": r[19].text(),
        "last_error": r[20].text(),
        "last_print_result": r[21].text(),
        "editor_lite_hint": store::truthy(&r[22]),
        "created_at": r[23].s(),
        "updated_at": r[24].s(),
        "kind": crate::printing::normalize_printer_kind(&r.get(25).map(|v| v.s()).unwrap_or_default()),
        "uri": r.get(26).and_then(|v| v.text()),
        "capabilities": r.get(27).and_then(|v| v.text()).and_then(|raw| serde_json::from_str::<Value>(&raw).ok()),
        "default_media": r.get(28).and_then(|v| v.text()),
        "cups_queue": r.get(29).and_then(|v| v.text()),
        "color_supported": r.get(30).map(store::truthy).unwrap_or(false),
        "duplex_supported": r.get(31).map(store::truthy).unwrap_or(false),
        "sheet_cursor": r.get(32).and_then(|v| v.int()).unwrap_or(0),
        "print_color": r.get(33).map(store::truthy).unwrap_or(true),
        "effective_size_id": r[13].text().or_else(|| r[12].text()),
    })
}

fn parse_geom(v: &DVal) -> f32 {
    v.s().parse::<f32>().ok().or_else(|| v.int().map(|n| n as f32)).unwrap_or(0.0)
}

pub async fn load_template_raw(repo: &ClientRepository, layout_id: &str) -> Result<Value, String> {
    let rows = q(
        repo,
        "SELECT t.layout_id, t.table_id, t.size_id, t.rotation, t.length_mode, t.continuous_length_mm::text, t.monochrome_preview::int, t.options_json, l.name, l.items
         FROM label_templates t JOIN layouts l ON l.id = t.layout_id WHERE t.layout_id = ?1",
        &[DVal::t(layout_id)],
    ).await?;
    let r = rows.first().ok_or("label template not found")?;
    let widgets = q(repo, "SELECT id, widget_type, x::text, y::text, w::text, h::text, z, props FROM widgets WHERE layout_id = ?1 ORDER BY z, id", &[DVal::t(layout_id)]).await?;
    let bindings = q(repo, "SELECT widget_id, source, field_id, builtin_key, format, prefix FROM label_bindings WHERE layout_id = ?1", &[DVal::t(layout_id)]).await?;
    let template = json!({
        "layout_id": r[0].s(),
        "table_id": r[1].text(),
        "size_id": r[2].text(),
        "rotation": r[3].int().unwrap_or(0),
        "length_mode": r[4].s(),
        "continuous_length_mm": r[5].text().and_then(|s| s.parse::<f64>().ok()),
        "monochrome_preview": store::truthy(&r[6]),
        "options": serde_json::from_str::<Value>(&r[7].s()).unwrap_or(json!({})),
        "name": r[8].s(),
        "widgets": widgets.iter().map(|w| json!({
            "id": w[0].s(), "widget_type": w[1].s(),
            "x": parse_geom(&w[2]),
            "y": parse_geom(&w[3]),
            "w": parse_geom(&w[4]),
            "h": parse_geom(&w[5]),
            "z": w[6].int().unwrap_or(0),
            "props": serde_json::from_str::<Value>(&w[7].s()).unwrap_or(json!({})),
        })).collect::<Vec<_>>(),
        "bindings": bindings.iter().map(|b| json!({
            "widget_id": b[0].s(), "source": b[1].s(), "field_id": b[2].text(),
            "builtin_key": b[3].text(), "format": b[4].text(), "prefix": b[5].text(),
        })).collect::<Vec<_>>(),
    });
    Ok(template)
}

pub async fn load_template(repo: &ClientRepository, layout_id: &str) -> Result<Value, String> {
    let mut template = load_template_raw(repo, layout_id).await?;
    let mut field_keys = HashMap::new();
    if let Some(tid) = template["table_id"].as_str() {
        if let Ok(rows) = q(repo, "SELECT id, field_key FROM data_fields WHERE table_id = ?1", &[DVal::t(tid)]).await {
            for row in rows {
                field_keys.insert(row[0].s(), row[1].s());
            }
        }
    }
    crate::printing::convert::convert_legacy_label(&mut template, &field_keys);
    Ok(template)
}

async fn render_for_printer(
    repo: &ClientRepository,
    template: &Value,
    printer: &Value,
    table_id: Option<&str>,
    record_id: Option<&str>,
    sample: bool,
) -> Result<(Vec<u8>, Option<String>), String> {
    let template_size_id = template["size_id"].as_str().unwrap_or("dk-1201");
    if let Some(size) = store::get_size(repo, template_size_id).await? {
        if crate::printing::catalog::is_office_size_kind(size["kind"].as_str().unwrap_or("")) {
            return Err("page and sheet sizes cannot print on the current QL path".into());
        }
    }
    let effective = printer["override_size_id"].as_str()
        .or_else(|| printer["detected_size_id"].as_str())
        .unwrap_or(template_size_id);
    let scale = printer["scale_to_fit"].as_bool().unwrap_or(false);
    let mismatch = effective != template_size_id;
    if mismatch && !scale {
        let size = store::get_size(repo, template_size_id).await?.ok_or("label size missing")?;
        let png = render_template(repo, template, &size, table_id, record_id, sample).await?;
        return Ok((png, Some("wrong_media".into())));
    }
    let render_size_id = if mismatch && scale { effective } else { template_size_id };
    let size = store::get_size(repo, render_size_id).await?.ok_or("label size missing")?;
    let mut png = render_template(repo, template, &size, table_id, record_id, sample).await?;
    if mismatch && scale {
        let dest = store::get_size(repo, effective).await?.ok_or("effective size missing")?;
        png = render::scale_to_fit(&png, dest["printable_w"].as_i64().unwrap_or(306) as u32, dest["printable_l"].as_i64().unwrap_or(991).max(150) as u32)?;
    }
    Ok((png, None))
}

pub async fn render_template(
    repo: &ClientRepository,
    template: &Value,
    size: &Value,
    table_id: Option<&str>,
    record_id: Option<&str>,
    sample: bool,
) -> Result<Vec<u8>, String> {
    let mut values = HashMap::new();
    if sample {
        values.insert("sample".into(), "SAMPLE".into());
        if let Some(tid) = table_id.or(template["table_id"].as_str()) {
            let fields = q(repo, "SELECT field_key, label FROM data_fields WHERE table_id = ?1", &[DVal::t(tid)]).await?;
            for f in fields {
                values.insert(f[0].s(), format!("Sample {}", f[1].s()));
            }
        }
    } else if let (Some(tid), Some(rid)) = (table_id.or(template["table_id"].as_str()), record_id) {
        let rows = q(repo, "SELECT values_json FROM data_records WHERE id = ?1 AND table_id = ?2 AND deleted_at IS NULL", &[DVal::t(rid), DVal::t(tid)]).await?;
        if let Some(row) = rows.first() {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&row[0].s()) {
                for (k, v) in map {
                    values.insert(k, value_text(&v));
                }
            }
        }
    }
    let mut builtins = HashMap::new();
    builtins.insert("submitted_at".into(), now());
    builtins.insert("record_id".into(), record_id.unwrap_or("TEST").chars().take(8).collect());
    builtins.insert("client_name".into(), "Kiosk".into());
    if sample {
        builtins.insert("client_name".into(), "Test print".into());
        builtins.insert("record_id".into(), "TESTPRNT".into());
    }
    let field_key_rows = if let Some(tid) = table_id.or(template["table_id"].as_str()) {
        q(repo, "SELECT id, field_key FROM data_fields WHERE table_id = ?1", &[DVal::t(tid)]).await.unwrap_or_default()
    } else { Vec::new() };
    let field_keys: Vec<(String, String)> = field_key_rows.iter().map(|r| (r[0].s(), r[1].s())).collect();
    let mut field_map = HashMap::new();
    for (id, key) in &field_keys {
        field_map.insert(id.clone(), key.clone());
    }
    let mut converted = template.clone();
    crate::printing::convert::convert_legacy_label(&mut converted, &field_map);
    let mut widgets = Vec::new();
    if let Some(list) = converted["widgets"].as_array() {
        for w in list {
            let mut props = w["props"].clone();
            if let Some(binding) = converted["bindings"].as_array().and_then(|bs| bs.iter().find(|b| b["widget_id"] == w["id"])) {
                crate::printing::convert::merge_bindings_for_render(&mut props, binding, &field_keys);
            }
            widgets.push(RenderWidget {
                id: w["id"].as_str().unwrap_or("").into(),
                widget_type: w["widget_type"].as_str().unwrap_or("text").into(),
                x: w["x"].as_f64().unwrap_or(0.0) as f32,
                y: w["y"].as_f64().unwrap_or(0.0) as f32,
                w: w["w"].as_f64().unwrap_or(0.0) as f32,
                h: w["h"].as_f64().unwrap_or(0.0) as f32,
                z: w["z"].as_i64().unwrap_or(0) as i32,
                props,
            });
        }
    }
    let mut printable_l = size["printable_l"].as_i64().unwrap_or(0);
    if size["kind"] == "continuous" {
        let mm = template["continuous_length_mm"].as_f64().or_else(|| size["default_length_mm"].as_f64()).unwrap_or(90.0);
        printable_l = crate::printing::catalog::mm_to_dots(mm) as i64;
    }
    let images = crate::code_symbol::collect_logo_images_resolved(
        repo,
        converted["widgets"].as_array().map(Vec::as_slice).unwrap_or(&[]),
    )
    .await;
    let req = RenderRequest {
        size: RenderSize {
            printable_w: size["printable_w"].as_i64().unwrap_or(306) as i32,
            printable_l: printable_l as i32,
            kind: size["kind"].as_str().unwrap_or("die_cut").into(),
            rotation: template["rotation"].as_i64().unwrap_or(0) as i32,
        },
        widgets: &widgets,
        values: &values,
        builtins: &builtins,
        images: &images,
    };
    let (_w, _h, png) = render::render_label(&req)?;
    Ok(png)
}

pub async fn render_office_preview(
    repo: &ClientRepository,
    template: &Value,
    size: &Value,
    table_id: Option<&str>,
    record_id: Option<&str>,
    sample: bool,
    opts: &crate::printing::office::OfficeRenderOpts,
    pdf: bool,
) -> Result<(Vec<u8>, &'static str), String> {
    let png_or_setup = render_template_widgets(repo, template, size, table_id, record_id, sample).await?;
    let pages = crate::printing::office::render_office_pages(size, &png_or_setup.as_request(), opts)?;
    let color = crate::printing::office::office_prints_color(size["color"].as_str().unwrap_or(""), opts.color_supported);
    if pdf {
        Ok((crate::printing::office::pages_to_pdf(&pages, color)?, "application/pdf"))
    } else {
        Ok((crate::printing::office::pages_to_png(&pages)?, "image/png"))
    }
}

struct PreparedRender {
    size: render::RenderSize,
    widgets: Vec<render::RenderWidget>,
    values: HashMap<String, String>,
    builtins: HashMap<String, String>,
    images: HashMap<String, Vec<u8>>,
}

impl PreparedRender {
    fn as_request(&self) -> render::RenderRequest<'_> {
        render::RenderRequest {
            size: self.size.clone(),
            widgets: &self.widgets,
            values: &self.values,
            builtins: &self.builtins,
            images: &self.images,
        }
    }
}

async fn render_template_widgets(
    repo: &ClientRepository,
    template: &Value,
    size: &Value,
    table_id: Option<&str>,
    record_id: Option<&str>,
    sample: bool,
) -> Result<PreparedRender, String> {
    let mut values = HashMap::new();
    if sample {
        values.insert("sample".into(), "SAMPLE".into());
        if let Some(tid) = table_id.or(template["table_id"].as_str()) {
            let fields = q(repo, "SELECT field_key, label FROM data_fields WHERE table_id = ?1", &[DVal::t(tid)]).await?;
            for f in fields {
                values.insert(f[0].s(), format!("Sample {}", f[1].s()));
            }
        }
    } else if let (Some(tid), Some(rid)) = (table_id.or(template["table_id"].as_str()), record_id) {
        let rows = q(repo, "SELECT values_json FROM data_records WHERE id = ?1 AND table_id = ?2 AND deleted_at IS NULL", &[DVal::t(rid), DVal::t(tid)]).await?;
        if let Some(row) = rows.first() {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&row[0].s()) {
                for (k, v) in map {
                    values.insert(k, value_text(&v));
                }
            }
        }
    }
    let mut builtins = HashMap::new();
    builtins.insert("submitted_at".into(), now());
    builtins.insert("record_id".into(), record_id.unwrap_or("TEST").chars().take(8).collect());
    builtins.insert("client_name".into(), "Kiosk".into());
    if sample {
        builtins.insert("client_name".into(), "Test print".into());
        builtins.insert("record_id".into(), "TESTPRNT".into());
    }
    let field_key_rows = if let Some(tid) = table_id.or(template["table_id"].as_str()) {
        q(repo, "SELECT id, field_key FROM data_fields WHERE table_id = ?1", &[DVal::t(tid)]).await.unwrap_or_default()
    } else { Vec::new() };
    let field_keys: Vec<(String, String)> = field_key_rows.iter().map(|r| (r[0].s(), r[1].s())).collect();
    let mut field_map = HashMap::new();
    for (id, key) in &field_keys {
        field_map.insert(id.clone(), key.clone());
    }
    let mut converted = template.clone();
    crate::printing::convert::convert_legacy_label(&mut converted, &field_map);
    let mut widgets = Vec::new();
    if let Some(list) = converted["widgets"].as_array() {
        for w in list {
            let mut props = w["props"].clone();
            if let Some(binding) = converted["bindings"].as_array().and_then(|bs| bs.iter().find(|b| b["widget_id"] == w["id"])) {
                crate::printing::convert::merge_bindings_for_render(&mut props, binding, &field_keys);
            }
            widgets.push(render::RenderWidget {
                id: w["id"].as_str().unwrap_or("").into(),
                widget_type: w["widget_type"].as_str().unwrap_or("text").into(),
                x: w["x"].as_f64().unwrap_or(0.0) as f32,
                y: w["y"].as_f64().unwrap_or(0.0) as f32,
                w: w["w"].as_f64().unwrap_or(0.0) as f32,
                h: w["h"].as_f64().unwrap_or(0.0) as f32,
                z: w["z"].as_i64().unwrap_or(0) as i32,
                props,
            });
        }
    }
    let images = crate::code_symbol::collect_logo_images_resolved(
        repo,
        converted["widgets"].as_array().map(Vec::as_slice).unwrap_or(&[]),
    )
    .await;
    Ok(PreparedRender {
        size: render::RenderSize {
            printable_w: size["printable_w"].as_i64().unwrap_or(306) as i32,
            printable_l: size["printable_l"].as_i64().unwrap_or(991) as i32,
            kind: size["kind"].as_str().unwrap_or("page").into(),
            rotation: 0,
        },
        widgets,
        values,
        builtins,
        images,
    })
}

/// Preview PNG in the same orientation as the Templates label canvas.
pub async fn render_template_preview(
    repo: &ClientRepository,
    template: &Value,
    size: &Value,
    table_id: Option<&str>,
    record_id: Option<&str>,
    sample: bool,
) -> Result<Vec<u8>, String> {
    render_template_oriented(repo, template, size, table_id, record_id, sample, false).await
}

async fn render_template_oriented(
    repo: &ClientRepository,
    template: &Value,
    size: &Value,
    table_id: Option<&str>,
    record_id: Option<&str>,
    sample: bool,
    printer_oriented: bool,
) -> Result<Vec<u8>, String> {
    let png = render_template(repo, template, size, table_id, record_id, sample).await?;
    if printer_oriented || template["rotation"].as_i64().unwrap_or(0) != 90 {
        return Ok(png);
    }
    render::printer_png_to_editor(&png)
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => if *b { "Yes".into() } else { "No".into() },
        Value::Array(items) => items.iter().map(value_text).collect::<Vec<_>>().join(", "),
        Value::Object(map) => map.get("name").map(value_text).unwrap_or_else(|| v.to_string()),
        Value::Null => String::new(),
    }
}

pub async fn claim_next(repo: &ClientRepository, client_id: &str) -> Result<Option<Value>, String> {
    claim_next_for(repo, client_id, false).await
}

pub async fn claim_next_for(repo: &ClientRepository, client_id: &str, office_print: bool) -> Result<Option<Value>, String> {
    store::cleanup(repo).await.ok();
    let now = now();
    let version_rows = q(repo, "SELECT version FROM clients WHERE id=?1", &[DVal::t(client_id)]).await.unwrap_or_default();
    let version_ok = client_version_supports_office_print(version_rows.first().and_then(|r| r[0].text()).as_deref());
    let allow_pdf = office_print || version_ok;
    let rows = if allow_pdf {
        q(
            repo,
            "SELECT id FROM print_jobs WHERE client_id = ?1 AND status = 'queued' AND expires_at >= ?2 ORDER BY created_at LIMIT 1",
            &[DVal::t(client_id), DVal::t(&now)],
        ).await?
    } else {
        q(
            repo,
            "SELECT id FROM print_jobs WHERE client_id = ?1 AND status = 'queued' AND expires_at >= ?2 AND COALESCE(document_kind, 'png') = 'png' ORDER BY created_at LIMIT 1",
            &[DVal::t(client_id), DVal::t(&now)],
        ).await?
    };
    let Some(row) = rows.first() else { return Ok(None); };
    let id = row[0].s();
    x(repo, "UPDATE print_jobs SET status='sent', claimed_at=?2, attempts=attempts+1 WHERE id=?1 AND status='queued'", &[DVal::t(&id), DVal::t(&now)]).await?;
    job_payload(repo, &id, true).await
}

pub async fn job_payload(repo: &ClientRepository, id: &str, include_png: bool) -> Result<Option<Value>, String> {
    let rows = q(
        repo,
        "SELECT j.id, j.printer_id, j.client_id, j.template_id, j.status, j.copies, j.error_code, j.error_text, j.raster_path, j.expires_at, j.trigger, j.local_route::int, p.auto_cut::int, p.cut_every, COALESCE(p.override_size_id, p.detected_size_id), p.scale_to_fit::int, j.document_kind, p.uri, p.kind, p.color_supported::int, j.start_index, t.size_id, p.print_color::int
         FROM print_jobs j LEFT JOIN printers p ON p.id = j.printer_id LEFT JOIN label_templates t ON t.layout_id = j.template_id WHERE j.id = ?1",
        &[DVal::t(id)],
    ).await?;
    let Some(r) = rows.first() else { return Ok(None); };
    let mut payload = json!({
        "id": r[0].s(),
        "printer_id": r[1].text(),
        "client_id": r[2].text(),
        "template_id": r[3].text(),
        "status": r[4].s(),
        "copies": r[5].int().unwrap_or(1),
        "error_code": r[6].text(),
        "error_text": r[7].text(),
        "expires_at": r[9].s(),
        "trigger": r[10].s(),
        "local_route": store::truthy(&r[11]),
        "auto_cut": store::truthy(&r[12]),
        "cut_every": r[13].int().unwrap_or(1),
        "size_id": r.get(21).and_then(|v| v.text()).or_else(|| r[14].text()),
        "scale_to_fit": store::truthy(&r[15]),
    });
    let document_kind = r.get(16).map(|v| v.s()).unwrap_or_else(|| "png".into());
    if document_kind == "pdf" {
        payload["document_kind"] = json!("pdf");
        payload["printer_uri"] = json!(r.get(17).and_then(|v| v.text()));
        payload["printer_kind"] = json!("standard");
        payload["color"] = json!(r.get(19).map(store::truthy).unwrap_or(false) && r.get(22).map(store::truthy).unwrap_or(true));
        payload["sides"] = json!("one-sided");
        payload["start_index"] = json!(r.get(20).and_then(|v| v.int()).unwrap_or(0));
        if include_png {
            if let Some(path) = r[8].text() {
                if let Ok(pdf) = store::read_png(&path) {
                    payload["pdf_base64"] = json!(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, pdf));
                }
            }
            if let Some(size_id) = payload["size_id"].as_str().map(str::to_string) {
                payload["size"] = store::get_size(repo, &size_id).await?.unwrap_or(json!({}));
            }
        }
    } else if include_png {
        if let Some(path) = r[8].text() {
            if let Ok(png) = store::read_png(&path) {
                payload["png_base64"] = json!(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png));
            }
        }
        if let Some(size_id) = r[14].text() {
            payload["size"] = store::get_size(repo, &size_id).await?.unwrap_or(json!({}));
        }
    }
    Ok(Some(payload))
}

pub fn kiosk_public_status(status: &str, error_code: Option<&str>) -> Value {
    let message = match status {
        "printed" => "Please take your badge",
        "queued" | "sent" | "printing" => "Printing your badge...",
        _ => "Your badge could not be printed. Please see the front desk.",
    };
    json!({
        "status": status,
        "message": message,
        "error": if matches!(status, "failed" | "expired" | "held" | "cancelled") { Some("front_desk") } else { None },
        "error_code": error_code.filter(|_| false),
    })
}

pub fn route_is_local(printer_client: &str, submitting_client: &str) -> bool {
    !printer_client.is_empty() && printer_client == submitting_client
}

pub fn mismatch_action(template_size: &str, effective_size: &str, scale_to_fit: bool) -> &'static str {
    if template_size == effective_size { "print" }
    else if scale_to_fit { "scale" }
    else { "hold" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_route_when_printer_is_on_same_client() {
        assert!(route_is_local("kiosk-a", "kiosk-a"));
        assert!(!route_is_local("kiosk-b", "kiosk-a"));
    }

    #[test]
    fn mismatch_holds_unless_scale_to_fit() {
        assert_eq!(mismatch_action("dk-1201", "dk-1201", false), "print");
        assert_eq!(mismatch_action("dk-1201", "dk-1202", false), "hold");
        assert_eq!(mismatch_action("dk-1201", "dk-1202", true), "scale");
    }

    fn sample_label_layout(id: &str) -> crate::models::Layout {
        crate::models::Layout {
            id: id.into(),
            name: "Geometry round trip".into(),
            widgets: vec![
                crate::models::Widget { id: format!("{id}-border"), widget_type: crate::models::WidgetType::Rectangle, x: 2.0, y: 2.0, w: 96.0, h: 96.0, z: 1, props: json!({"fill": false}) },
                crate::models::Widget { id: format!("{id}-title"), widget_type: crate::models::WidgetType::Text, x: 8.0, y: 10.0, w: 84.0, h: 18.0, z: 2, props: json!({"text":"VISITOR","font_size":22,"align":"center","bold":true}) },
                crate::models::Widget { id: format!("{id}-qr"), widget_type: crate::models::WidgetType::Qr, x: 70.0, y: 70.0, w: 22.0, h: 22.0, z: 3, props: json!({"source":"builtin","builtin_key":"record_id"}) },
            ],
            interactive: false,
            canvas_orientation: "portrait".into(),
            folder_id: None,
            page_type: "single".into(),
            timing_mode: "global".into(),
            duration: 15,
            shuffle: false,
            items: vec![],
            created_at: "2026-12-23T00:00:00Z".into(),
            updated_at: "2026-12-23T00:00:00Z".into(),
            data_capture: None,
            interactive_theme: None,
            kind: "label".into(), publish_at: None, expires_at: None,
        }
    }

    #[tokio::test]
    async fn label_widget_geometry_round_trips_from_postgres_floats() {
        let repo = crate::test_db::repo().await;
        store::ensure_ready(&repo).await.expect("seed");
        let id = format!("label-geom-{}", uuid::Uuid::new_v4());
        repo.save_layout(&sample_label_layout(&id)).await.expect("save layout");
        x(&repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES (?1,NULL,'dk-1201',90,'fixed',true,'{}',?2,?2)", &[DVal::t(&id), DVal::t("2026-12-23T00:00:00Z")]).await.expect("insert template");

        let stored = q(&repo, "SELECT x::text, y::text, w::text, h::text FROM widgets WHERE id=?1", &[DVal::t(format!("{id}-title"))]).await.expect("stored geometry");
        assert_eq!(stored[0][0].s().parse::<f32>().unwrap(), 8.0);
        assert_eq!(stored[0][1].s().parse::<f32>().unwrap(), 10.0);

        let loaded = load_template(&repo, &id).await.expect("load template");
        let widgets = loaded["widgets"].as_array().expect("widgets");
        let title = widgets.iter().find(|w| w["id"] == json!(format!("{id}-title"))).expect("title widget");
        assert_eq!(title["x"].as_f64().unwrap(), 8.0);
        assert_eq!(title["y"].as_f64().unwrap(), 10.0);
        assert_eq!(title["w"].as_f64().unwrap(), 84.0);
        assert_eq!(title["h"].as_f64().unwrap(), 18.0);
        assert!(widgets.iter().all(|w| w["w"].as_f64().unwrap() > 0.0 && w["h"].as_f64().unwrap() > 0.0), "saved sizes must survive the load");

        let size = store::get_size(&repo, "dk-1201").await.expect("size").expect("dk-1201");
        let png = render_template(&repo, &loaded, &size, None, None, true).await.expect("preview");
        let (width, height, pixels) = crate::printing::png1::decode_png_luma(&png).expect("decode preview");
        assert_eq!((width, height), (306, 991));
        let mut ink_outside_corner = false;
        for y in 0..height {
            for x in 0..width {
                if pixels[(y * width + x) as usize] == 0 && !(x >= 272 && y <= 42) {
                    ink_outside_corner = true;
                }
            }
        }
        assert!(ink_outside_corner, "preview must paint widgets across the label, not only the rotated top-right corner");
    }

    #[tokio::test]
    async fn dval_reads_double_precision_widget_columns() {
        let repo = crate::test_db::repo().await;
        let id = format!("float-probe-{}", uuid::Uuid::new_v4());
        repo.save_layout(&sample_label_layout(&id)).await.expect("save layout");
        let rows = q(&repo, "SELECT x, y, w, h FROM widgets WHERE id=?1", &[DVal::t(format!("{id}-title"))]).await.expect("read floats");
        assert_eq!(rows[0][0].s().parse::<f32>().unwrap(), 8.0);
        assert_eq!(rows[0][1].s().parse::<f32>().unwrap(), 10.0);
        assert_eq!(rows[0][2].s().parse::<f32>().unwrap(), 84.0);
        assert_eq!(rows[0][3].s().parse::<f32>().unwrap(), 18.0);
    }

    #[tokio::test]
    async fn ql_printer_without_explicit_kind_still_claims_png_jobs() {
        let _env = crate::PROCESS_ENV_TEST_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("screentra-print-kind-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("uploads")).unwrap();
        std::env::set_var("SIGNAGE_DATA_DIR", &dir);
        let repo = crate::test_db::repo().await;
        store::ensure_ready(&repo).await.expect("seed");
        let stamp = now();
        repo.save_layout(&sample_label_layout("label-kind-ql")).await.expect("save layout");
        x(&repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES ('label-kind-ql',NULL,'dk-1201',0,'fixed',true,'{}',?1,?1)", &[DVal::t(&stamp)]).await.expect("insert template");
        x(&repo, "INSERT INTO clients (id, name, address, last_seen, enrolled) VALUES ('kiosk-kind','Kind kiosk','127.0.0.1',?1,true)", &[DVal::t(&stamp)]).await.expect("insert client");
        x(&repo, "INSERT INTO printers (id, client_id, connection, vendor_id, product_id, model, serial, status, detected_size_id, auto_cut, cut_every, enabled, created_at, updated_at) VALUES ('printer-kind','kiosk-kind','usb','04f9','209d','QL-800','KINDSERIAL','ready','dk-1201',true,1,true,?1,?1)", &[DVal::t(&stamp)]).await.expect("insert printer");

        let printer = get_printer(&repo, "printer-kind").await.expect("load").expect("printer");
        assert_eq!(printer["kind"], json!("ql"));

        let job = enqueue(&repo, Enqueue {
            template_id: "label-kind-ql".into(), table_id: None, record_id: None, trigger: "test".into(),
            reprint_of: None, copies: 1, requested_by: None, submitting_client: Some("kiosk-kind".into()),
            printer_id: Some("printer-kind".into()), sample: true,
        }).await.expect("enqueue ql job");
        let claimed = claim_next(&repo, "kiosk-kind").await.expect("claim").expect("queued job");
        assert_eq!(claimed["id"], job["job_id"]);
        assert!(claimed["png_base64"].as_str().is_some_and(|png| !png.is_empty()), "{claimed}");
        assert!(claimed.get("pdf_base64").is_none(), "QL jobs stay PNG: {claimed}");
        assert!(claimed.get("document_kind").is_none(), "QL payload stays unchanged: {claimed}");
        assert_eq!(claimed["size_id"], json!("dk-1201"));
    }

    #[tokio::test]
    async fn standard_sheet_job_is_pdf_and_old_players_do_not_claim_it() {
        let _env = crate::PROCESS_ENV_TEST_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("screentra-print-office-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("uploads")).unwrap();
        std::env::set_var("SIGNAGE_DATA_DIR", &dir);
        let repo = crate::test_db::repo().await;
        store::ensure_ready(&repo).await.expect("seed");
        let stamp = now();
        repo.save_layout(&sample_label_layout("label-office-sheet")).await.expect("save layout");
        x(&repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES ('label-office-sheet',NULL,'avery-5160',0,'fixed',false,'{}',?1,?1)", &[DVal::t(&stamp)]).await.expect("insert template");
        x(&repo, "INSERT INTO clients (id, name, address, last_seen, enrolled, version) VALUES ('kiosk-office','Office kiosk','127.0.0.1',?1,true,'0.1.22-rc.37')", &[DVal::t(&stamp)]).await.expect("insert client");
        x(&repo, "INSERT INTO printers (id, client_id, connection, model, serial, status, enabled, kind, uri, color_supported, duplex_supported, default_media, auto_cut, cut_every, created_at, updated_at) VALUES ('printer-office','kiosk-office','network','Office Laser','office-1','ready',true,'standard','ipp://10.0.0.8:631/ipp/print',true,true,'letter',false,1,?1,?1)", &[DVal::t(&stamp)]).await.expect("insert printer");

        let job = enqueue(&repo, Enqueue {
            template_id: "label-office-sheet".into(), table_id: None, record_id: None, trigger: "test".into(),
            reprint_of: None, copies: 3, requested_by: None, submitting_client: Some("kiosk-office".into()),
            printer_id: Some("printer-office".into()), sample: true,
        }).await.expect("enqueue office job");
        assert!(claim_next(&repo, "kiosk-office").await.expect("old claim").is_none(), "old players must not receive PDF jobs");
        let claimed = claim_next_for(&repo, "kiosk-office", true).await.expect("claim").expect("queued pdf job");
        assert_eq!(claimed["id"], job["job_id"]);
        assert_eq!(claimed["document_kind"], json!("pdf"));
        assert!(claimed["pdf_base64"].as_str().is_some_and(|pdf| pdf.starts_with("JVBER")), "{claimed}");
        assert!(claimed.get("png_base64").is_none(), "{claimed}");
        assert_eq!(claimed["sides"], json!("one-sided"));
        assert_eq!(claimed["color"], json!(true));
        assert_eq!(claimed["copies"], json!(1));
        assert_eq!(claimed["start_index"], json!(0));
        assert_eq!(claimed["printer_uri"], json!("ipp://10.0.0.8:631/ipp/print"));
        let printer = get_printer(&repo, "printer-office").await.expect("load").expect("printer");
        assert_eq!(printer["sheet_cursor"], json!(1));

        let expires = q(&repo, "SELECT created_at, expires_at, document_kind FROM print_jobs WHERE id=?1", &[DVal::t(job["job_id"].as_str().unwrap())]).await.unwrap();
        assert_eq!(expires[0][2].s(), "pdf");
        let created = chrono::DateTime::parse_from_rfc3339(&expires[0][0].s()).unwrap();
        let until = chrono::DateTime::parse_from_rfc3339(&expires[0][1].s()).unwrap();
        assert!(until - created >= Duration::seconds(500), "standard TTL should be longer than QL");

        let ql = enqueue(&repo, Enqueue {
            template_id: "label-office-sheet".into(), table_id: None, record_id: None, trigger: "test".into(),
            reprint_of: None, copies: 1, requested_by: None, submitting_client: Some("kiosk-office".into()),
            printer_id: None, sample: true,
        }).await;
        assert!(ql.is_ok(), "same-client office template should resolve the standard printer");

        x(&repo, "UPDATE printers SET capabilities_json=?2, default_media='a4', sheet_cursor=0 WHERE id=?1", &[
            DVal::t("printer-office"),
            DVal::t(r#"{"media_ready":["iso_a4_210x297mm"]}"#),
        ]).await.unwrap();
        let held = enqueue(&repo, Enqueue {
            template_id: "label-office-sheet".into(), table_id: None, record_id: None, trigger: "test".into(),
            reprint_of: None, copies: 1, requested_by: None, submitting_client: Some("kiosk-office".into()),
            printer_id: Some("printer-office".into()), sample: true,
        }).await.expect("enqueue mismatch");
        assert_eq!(held["status"], json!("held"), "{held}");
        let printer = get_printer(&repo, "printer-office").await.expect("load").expect("printer");
        assert_eq!(printer["sheet_cursor"], json!(0), "held jobs do not advance the cursor");
    }
}
