use super::catalog::{self, validate_custom};
use super::jobs::{self, Enqueue};
use super::store::{self, now};
use crate::api::{require_client_command_token, ClientRepository};
use crate::interactive_data::{q, x, DVal};
use crate::middleware::AuthenticatedPrincipal;
use axum::{
    body::Body,
    extract::{FromRef, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

pub fn router<S>() -> Router<S>
where
    ClientRepository: FromRef<S>,
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/printers/discovered", get(list_discovered))
        .route("/api/label-sizes", get(list_sizes).post(create_size))
        .route("/api/label-sizes/{id}", get(get_size).patch(patch_size).delete(delete_size))
        .route("/api/printers", get(list_printers).post(add_printer))
        .route("/api/printers/scan", post(scan_printers))
        .route("/api/printers/{id}", get(get_printer).patch(patch_printer).delete(delete_printer))
        .route("/api/printers/{id}/test-print", post(test_print))
        .route("/api/label-templates", get(list_templates).post(create_template))
        .route("/api/label-templates/auto-generate", post(auto_generate))
        .route("/api/label-templates/{id}", get(get_template).patch(patch_template).delete(delete_template))
        .route("/api/label-templates/{id}/duplicate", post(duplicate_template))
        .route("/api/label-templates/{id}/preview", post(preview_template))
        .route("/api/layouts/{id}/print-triggers", get(get_triggers).put(put_triggers))
        .route("/api/print-jobs", get(list_jobs).post(create_job))
        .route("/api/print-jobs/{id}/reprint", post(reprint_job))
        .route("/api/print-settings", get(get_settings).put(put_settings))
        .route("/api/print-jobs/{id}/kiosk-status", get(kiosk_status))
        .route("/api/clients/{id}/printers/report", post(client_report))
        .route("/api/clients/{id}/printers/discovered", get(client_discovered))
        .route("/api/clients/{id}/print-jobs/next", get(client_next_job))
        .route("/api/clients/{id}/print-jobs/{job}/status", post(client_job_status))
        .route("/api/clients/{id}/print-jobs", post(client_submit_job))
        .route("/api/clients/{id}/print-requests", get(client_print_requests))
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({"error": msg.into()}))).into_response()
}

async fn audit(repo: &ClientRepository, principal: Option<&AuthenticatedPrincipal>, event: &str, target: Option<&str>, detail: Value) {
    let actor = principal.map(|p| p.username.as_str());
    let role = principal.map(|p| p.role.as_str());
    let _ = repo.record_audit_event(actor, role, event, target, "ok", Some(&detail.to_string()), &now()).await;
}

async fn list_sizes(State(repo): State<ClientRepository>) -> Response {
    match store::list_sizes(&repo, true).await {
        Ok(sizes) => Json(json!({"sizes": sizes})).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn get_size(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Response {
    match store::get_size(&repo, &id).await {
        Ok(Some(size)) => Json(size).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "Label size not found"),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct SizeBody {
    name: String,
    dk_code: Option<String>,
    kind: String,
    width_mm: f64,
    length_mm: Option<f64>,
    default_length_mm: Option<f64>,
    dots_total_w: Option<i32>,
    dots_total_l: Option<i32>,
    printable_w: Option<i32>,
    printable_l: Option<i32>,
    margin_top: Option<i32>,
    margin_bottom: Option<i32>,
    margin_left: Option<i32>,
    margin_right: Option<i32>,
    notes: Option<String>,
}

async fn create_size(
    State(repo): State<ClientRepository>,
    principal: Option<Extension<AuthenticatedPrincipal>>,
    Json(body): Json<SizeBody>,
) -> Response {
    if let Err(e) = store::ensure_ready(&repo).await { return err(StatusCode::INTERNAL_SERVER_ERROR, e); }
    let dots_w = body.dots_total_w.unwrap_or_else(|| catalog::mm_to_dots(body.width_mm));
    let length = body.length_mm.or(body.default_length_mm).unwrap_or(90.0);
    let dots_l = body.dots_total_l.unwrap_or_else(|| if body.kind == "continuous" { 0 } else { catalog::mm_to_dots(length) });
    let printable_w = body.printable_w.unwrap_or((dots_w - 36).max(1));
    let printable_l = body.printable_l.unwrap_or(if body.kind == "continuous" { catalog::mm_to_dots(length) } else { (dots_l - 70).max(1) });
    let margins = (body.margin_top.unwrap_or(0), body.margin_bottom.unwrap_or(0), body.margin_left.unwrap_or(0), body.margin_right.unwrap_or(0));
    if let Err(e) = validate_custom(&body.kind, body.width_mm, body.length_mm, body.default_length_mm, printable_w, printable_l, dots_w, dots_l.max(printable_l), margins) {
        return err(StatusCode::BAD_REQUEST, e);
    }
    let id = format!("custom-{}", store::new_id());
    let stamp = now();
    if let Err(e) = x(&repo, "INSERT INTO label_sizes (id,name,dk_code,kind,width_mm,length_mm,default_length_mm,dots_total_w,dots_total_l,printable_w,printable_l,margin_top,margin_bottom,margin_left,margin_right,color,builtin,verified,notes,created_by,created_at,updated_at) VALUES (?1,?2,?3,?4,CAST(?5 AS text)::double precision,CAST(?6 AS text)::double precision,CAST(?7 AS text)::double precision,?8,?9,?10,?11,?12,?13,?14,?15,'black',false,false,?16,?17,?18,?18)", &[
        DVal::t(&id), DVal::t(&body.name), DVal::ot(body.dk_code.as_deref()), DVal::t(&body.kind),
        DVal::t(body.width_mm.to_string()), DVal::ot(body.length_mm.map(|v| v.to_string()).as_deref()),
        DVal::ot(body.default_length_mm.map(|v| v.to_string()).as_deref()),
        DVal::i(dots_w as i64), DVal::i(dots_l as i64), DVal::i(printable_w as i64), DVal::i(printable_l as i64),
        DVal::i(margins.0 as i64), DVal::i(margins.1 as i64), DVal::i(margins.2 as i64), DVal::i(margins.3 as i64),
        DVal::ot(body.notes.as_deref()), DVal::ot(principal.as_ref().map(|p| p.username.as_str())), DVal::t(&stamp),
    ]).await { return err(StatusCode::INTERNAL_SERVER_ERROR, e); }
    audit(&repo, principal.as_ref().map(|p| &p.0), "label_size.create", Some(&id), json!({"name": body.name})).await;
    match store::get_size(&repo, &id).await {
        Ok(Some(size)) => (StatusCode::CREATED, Json(size)).into_response(),
        _ => err(StatusCode::INTERNAL_SERVER_ERROR, "size create failed"),
    }
}

async fn patch_size(State(repo): State<ClientRepository>, Path(id): Path<String>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<Value>) -> Response {
    let Some(existing) = store::get_size(&repo, &id).await.ok().flatten() else { return err(StatusCode::NOT_FOUND, "Label size not found"); };
    if existing["builtin"].as_bool() == Some(true) {
        return err(StatusCode::CONFLICT, "Built-in sizes are read-only");
    }
    let name = body.get("name").and_then(Value::as_str).unwrap_or(existing["name"].as_str().unwrap_or(""));
    let archived = body.get("archived").and_then(Value::as_bool);
    if archived == Some(true) {
        let _ = x(&repo, "UPDATE label_sizes SET archived_at=?2, updated_at=?2 WHERE id=?1 AND builtin=false", &[DVal::t(&id), DVal::t(now())]).await;
    } else {
        let _ = x(&repo, "UPDATE label_sizes SET name=?2, notes=COALESCE(?3, notes), archived_at=CASE WHEN ?4 = 'restore' THEN NULL ELSE archived_at END, updated_at=?5 WHERE id=?1 AND builtin=false", &[
            DVal::t(&id), DVal::t(name), DVal::ot(body.get("notes").and_then(Value::as_str)), DVal::t(if archived == Some(false) { "restore" } else { "" }), DVal::t(now()),
        ]).await;
    }
    audit(&repo, principal.as_ref().map(|p| &p.0), "label_size.update", Some(&id), json!({"name": name})).await;
    get_size(State(repo), Path(id)).await
}

async fn delete_size(State(repo): State<ClientRepository>, Path(id): Path<String>, principal: Option<Extension<AuthenticatedPrincipal>>) -> Response {
    let Some(existing) = store::get_size(&repo, &id).await.ok().flatten() else { return err(StatusCode::NOT_FOUND, "Label size not found"); };
    if existing["builtin"].as_bool() == Some(true) {
        return err(StatusCode::CONFLICT, "Built-in sizes cannot be deleted");
    }
    match store::size_in_use(&repo, &id).await {
        Ok(true) => return err(StatusCode::CONFLICT, "This size is in use. Archive it instead of deleting."),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
        _ => {}
    }
    let _ = x(&repo, "DELETE FROM label_sizes WHERE id=?1 AND builtin=false", &[DVal::t(&id)]).await;
    audit(&repo, principal.as_ref().map(|p| &p.0), "label_size.delete", Some(&id), json!({})).await;
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
struct PrinterQuery { search: Option<String>, group: Option<String> }

async fn list_printers(State(repo): State<ClientRepository>, Query(qparams): Query<PrinterQuery>) -> Response {
    let _ = store::ensure_ready(&repo).await;
    let rows = match q(&repo, "SELECT p.id FROM printers p LEFT JOIN clients c ON c.id = p.client_id ORDER BY c.name, p.model, p.serial", &[]).await {
        Ok(rows) => rows,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let mut printers = Vec::new();
    for row in rows {
        if let Ok(Some(p)) = jobs::get_printer(&repo, &row[0].s()).await {
            printers.push(p);
        }
    }
    if let Some(search) = qparams.search.as_deref().map(|s| s.to_lowercase()).filter(|s| !s.is_empty()) {
        printers.retain(|p| {
            [p["client_name"].as_str(), p["model"].as_str(), p["serial"].as_str(), p["detected_size_id"].as_str(), p["override_size_id"].as_str(), p["effective_size_id"].as_str()]
                .iter().flatten().any(|v| v.to_lowercase().contains(&search))
        });
    }
    if qparams.group.as_deref() == Some("client") {
        let mut groups: Vec<Value> = Vec::new();
        for p in printers {
            let cid = p["client_id"].as_str().unwrap_or("").to_string();
            if let Some(g) = groups.iter_mut().find(|g| g["client_id"] == cid) {
                g["printers"].as_array_mut().unwrap().push(p);
            } else {
                groups.push(json!({"client_id": cid, "client_name": p["client_name"], "printers": [p]}));
            }
        }
        return Json(json!({"groups": groups})).into_response();
    }
    Json(json!({"printers": printers})).into_response()
}

#[derive(Deserialize)]
struct ScanBody { client_id: Option<String> }

async fn scan_printers(State(repo): State<ClientRepository>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<ScanBody>) -> Response {
    let stamp = now();
    let scan_client = body.client_id.clone();
    let clients = if let Some(id) = scan_client.clone().filter(|s| !s.is_empty()) {
        vec![id]
    } else {
        q(&repo, "SELECT id FROM clients WHERE enrolled = true", &[]).await.unwrap_or_default().into_iter().map(|r| r[0].s()).collect()
    };
    for client_id in &clients {
        let _ = x(&repo, "INSERT INTO printer_scan_requests (id, client_id, requested_at, requested_by) VALUES (?1,?2,?3,?4)", &[
            DVal::t(store::new_id()), DVal::t(client_id), DVal::t(&stamp), DVal::ot(principal.as_ref().map(|p| p.username.as_str())),
        ]).await;
    }
    audit(&repo, principal.as_ref().map(|p| &p.0), "printer.scan", scan_client.as_deref(), json!({"clients": clients.len()})).await;
    Json(json!({"requested": clients.len(), "client_ids": clients})).into_response()
}

#[derive(Deserialize)]
struct AddPrinter {
    client_id: String,
    serial: String,
    model: Option<String>,
    vendor_id: Option<String>,
    product_id: Option<String>,
}

async fn add_printer(State(repo): State<ClientRepository>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<AddPrinter>) -> Response {
    let _ = store::ensure_ready(&repo).await;
    let existing = q(&repo, "SELECT id FROM printers WHERE client_id=?1 AND serial=?2", &[DVal::t(&body.client_id), DVal::t(&body.serial)]).await.unwrap_or_default();
    if let Some(row) = existing.first() {
        return jobs::get_printer(&repo, &row[0].s()).await.ok().flatten().map(|p| Json(p).into_response()).unwrap_or_else(|| err(StatusCode::INTERNAL_SERVER_ERROR, "printer missing"));
    }
    let id = store::new_id();
    let stamp = now();
    if let Err(e) = x(&repo, "INSERT INTO printers (id, client_id, connection, vendor_id, product_id, model, serial, status, auto_cut, cut_every, enabled, created_at, updated_at) VALUES (?1,?2,'usb',?3,?4,?5,?6,'offline',true,1,true,?7,?7)", &[
        DVal::t(&id), DVal::t(&body.client_id), DVal::ot(body.vendor_id.as_deref().or(Some(catalog::QL800_VENDOR))),
        DVal::ot(body.product_id.as_deref()), DVal::ot(body.model.as_deref().or(Some("QL-800"))), DVal::t(&body.serial), DVal::t(&stamp),
    ]).await { return err(StatusCode::INTERNAL_SERVER_ERROR, e); }
    audit(&repo, principal.as_ref().map(|p| &p.0), "printer.add", Some(&id), json!({"client_id": body.client_id, "serial": body.serial})).await;
    jobs::get_printer(&repo, &id).await.ok().flatten().map(|p| (StatusCode::CREATED, Json(p)).into_response()).unwrap_or_else(|| err(StatusCode::INTERNAL_SERVER_ERROR, "printer missing"))
}

async fn get_printer(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Response {
    match jobs::get_printer(&repo, &id).await {
        Ok(Some(mut p)) => {
            let jobs = q(&repo, "SELECT id, status, template_id, trigger, error_code, error_text, created_at, finished_at, reprint_of, requested_by FROM print_jobs WHERE printer_id=?1 ORDER BY created_at DESC LIMIT 25", &[DVal::t(&id)]).await.unwrap_or_default();
            p["recent_jobs"] = json!(jobs.iter().map(|j| json!({
                "id": j[0].s(), "status": j[1].s(), "template_id": j[2].text(), "trigger": j[3].s(),
                "error_code": j[4].text(), "error_text": j[5].text(), "created_at": j[6].s(),
                "finished_at": j[7].text(), "reprint_of": j[8].text(), "requested_by": j[9].text(),
            })).collect::<Vec<_>>());
            Json(p).into_response()
        }
        Ok(None) => err(StatusCode::NOT_FOUND, "Printer not found"),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn patch_printer(State(repo): State<ClientRepository>, Path(id): Path<String>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<Value>) -> Response {
    if jobs::get_printer(&repo, &id).await.ok().flatten().is_none() {
        return err(StatusCode::NOT_FOUND, "Printer not found");
    }
    if let Some(v) = body.get("override_size_id") {
        let _ = x(&repo, "UPDATE printers SET override_size_id=?2, updated_at=?3 WHERE id=?1", &[DVal::t(&id), DVal::ot(v.as_str()), DVal::t(now())]).await;
    }
    if let Some(v) = body.get("auto_cut").and_then(Value::as_bool) {
        let _ = x(&repo, "UPDATE printers SET auto_cut=(?2='true'), updated_at=?3 WHERE id=?1", &[DVal::t(&id), DVal::t(if v {"true"} else {"false"}), DVal::t(now())]).await;
    }
    if let Some(v) = body.get("cut_every").and_then(Value::as_i64) {
        let _ = x(&repo, "UPDATE printers SET cut_every=?2, updated_at=?3 WHERE id=?1", &[DVal::t(&id), DVal::i(v.clamp(1, 255)), DVal::t(now())]).await;
    }
    if let Some(v) = body.get("default_template_id") {
        let _ = x(&repo, "UPDATE printers SET default_template_id=?2, updated_at=?3 WHERE id=?1", &[DVal::t(&id), DVal::ot(v.as_str()), DVal::t(now())]).await;
    }
    if let Some(v) = body.get("scale_to_fit").and_then(Value::as_bool) {
        let _ = x(&repo, "UPDATE printers SET scale_to_fit=(?2='true'), updated_at=?3 WHERE id=?1", &[DVal::t(&id), DVal::t(if v {"true"} else {"false"}), DVal::t(now())]).await;
    }
    if let Some(v) = body.get("enabled").and_then(Value::as_bool) {
        let _ = x(&repo, "UPDATE printers SET enabled=(?2='true'), updated_at=?3 WHERE id=?1", &[DVal::t(&id), DVal::t(if v {"true"} else {"false"}), DVal::t(now())]).await;
    }
    audit(&repo, principal.as_ref().map(|p| &p.0), "printer.update", Some(&id), json!({"fields": body.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>())})).await;
    get_printer(State(repo), Path(id)).await
}

async fn delete_printer(State(repo): State<ClientRepository>, Path(id): Path<String>, principal: Option<Extension<AuthenticatedPrincipal>>) -> Response {
    let _ = x(&repo, "DELETE FROM printers WHERE id=?1", &[DVal::t(&id)]).await;
    audit(&repo, principal.as_ref().map(|p| &p.0), "printer.remove", Some(&id), json!({})).await;
    StatusCode::NO_CONTENT.into_response()
}

async fn test_print(State(repo): State<ClientRepository>, Path(id): Path<String>, principal: Option<Extension<AuthenticatedPrincipal>>) -> Response {
    let Some(printer) = jobs::get_printer(&repo, &id).await.ok().flatten() else { return err(StatusCode::NOT_FOUND, "Printer not found"); };
    let template_id = printer["default_template_id"].as_str().map(str::to_string);
    let template_id = if let Some(t) = template_id { t } else {
        match ensure_test_template(&repo).await {
            Ok(id) => id,
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
        }
    };
    match jobs::enqueue(&repo, Enqueue {
        template_id, table_id: None, record_id: None, trigger: "test".into(), reprint_of: None, copies: 1,
        requested_by: principal.as_ref().map(|p| p.username.clone()), submitting_client: printer["client_id"].as_str().map(str::to_string),
        printer_id: Some(id.clone()), sample: true,
    }).await {
        Ok(job) => {
            audit(&repo, principal.as_ref().map(|p| &p.0), "printer.test_print", Some(&id), json!({"job_id": job["job_id"]})).await;
            Json(job).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn ensure_test_template(repo: &ClientRepository) -> Result<String, String> {
    let id = "label-test-print";
    if repo.get_layout(id).await?.is_some() {
        return Ok(id.into());
    }
    let stamp = now();
    let layout = crate::models::Layout {
        id: id.into(), name: "Printer test label".into(), widgets: vec![
            crate::models::Widget { id: "t-title".into(), widget_type: crate::models::WidgetType::Text, x: 4.0, y: 6.0, w: 92.0, h: 18.0, z: 1, props: json!({"text":"SCREENTRA TEST","font_size":22,"align":"center","bold":true}) },
            crate::models::Widget { id: "t-note".into(), widget_type: crate::models::WidgetType::Text, x: 4.0, y: 30.0, w: 92.0, h: 40.0, z: 2, props: json!({"text":"No visitor data","font_size":16,"align":"center"}) },
        ],
        interactive: false, canvas_orientation: "portrait".into(), folder_id: None, page_type: "single".into(),
        timing_mode: "global".into(), duration: 15, shuffle: false, items: vec![], created_at: stamp.clone(), updated_at: stamp.clone(),
        data_capture: None, interactive_theme: None, kind: "label".into(), publish_at: None, expires_at: None,
    };
    repo.save_layout(&layout).await?;
    x(repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES (?1,NULL,'dk-1201',0,'fixed',true,'{}',?2,?2) ON CONFLICT (layout_id) DO NOTHING", &[DVal::t(id), DVal::t(&stamp)]).await?;
    Ok(id.into())
}

async fn list_templates(State(repo): State<ClientRepository>) -> Response {
    let _ = store::ensure_ready(&repo).await;
    let rows = q(&repo, "SELECT layout_id FROM label_templates ORDER BY updated_at DESC", &[]).await.unwrap_or_default();
    let mut out = Vec::new();
    for row in rows {
        if let Ok(t) = jobs::load_template(&repo, &row[0].s()).await { out.push(t); }
    }
    Json(json!({"templates": out})).into_response()
}

async fn create_template(State(repo): State<ClientRepository>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<Value>) -> Response {
    match save_template(&repo, None, body, principal.as_ref().map(|p| p.username.as_str())).await {
        Ok(t) => (StatusCode::CREATED, Json(t)).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn get_template(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Response {
    match jobs::load_template(&repo, &id).await {
        Ok(t) => Json(t).into_response(),
        Err(_) => err(StatusCode::NOT_FOUND, "Label template not found"),
    }
}

async fn patch_template(State(repo): State<ClientRepository>, Path(id): Path<String>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<Value>) -> Response {
    match save_template(&repo, Some(id), body, principal.as_ref().map(|p| p.username.as_str())).await {
        Ok(t) => Json(t).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn duplicate_template(State(repo): State<ClientRepository>, Path(id): Path<String>, principal: Option<Extension<AuthenticatedPrincipal>>) -> Response {
    let current = match jobs::load_template(&repo, &id).await {
        Ok(t) => t,
        Err(_) => return err(StatusCode::NOT_FOUND, "Label template not found"),
    };
    let mut body = current.clone();
    body["name"] = json!(format!("{} copy", current["name"].as_str().unwrap_or("Label")));
    if let Some(widgets) = body.get_mut("widgets").and_then(Value::as_array_mut) {
        let mut map = std::collections::HashMap::new();
        for widget in widgets.iter_mut() {
            let old = widget.get("id").and_then(Value::as_str).unwrap_or("w").to_string();
            let new_id = store::new_id();
            map.insert(old, new_id.clone());
            widget["id"] = json!(new_id);
        }
        if let Some(bindings) = body.get_mut("bindings").and_then(Value::as_array_mut) {
            for binding in bindings {
                if let Some(old) = binding.get("widget_id").and_then(Value::as_str).map(str::to_string) {
                    if let Some(new_id) = map.get(&old) {
                        binding["widget_id"] = json!(new_id);
                    }
                }
            }
        }
    }
    match save_template(&repo, None, body, principal.as_ref().map(|p| p.username.as_str())).await {
        Ok(t) => (StatusCode::CREATED, Json(t)).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn delete_template(State(repo): State<ClientRepository>, Path(id): Path<String>, principal: Option<Extension<AuthenticatedPrincipal>>) -> Response {
    let _ = x(&repo, "DELETE FROM layouts WHERE id=?1 AND kind='label'", &[DVal::t(&id)]).await;
    audit(&repo, principal.as_ref().map(|p| &p.0), "label_template.delete", Some(&id), json!({})).await;
    StatusCode::NO_CONTENT.into_response()
}

async fn save_template(repo: &ClientRepository, id: Option<String>, body: Value, actor: Option<&str>) -> Result<Value, String> {
    store::ensure_ready(repo).await?;
    let layout_id = id.clone().unwrap_or_else(store::new_id);
    let stamp = now();
    let mut body = body;
    if body.get("rollback_legacy").and_then(Value::as_bool) == Some(true) {
        if let Ok(current) = jobs::load_template_raw(repo, &layout_id).await {
            let mut restored = current;
            if crate::printing::convert::rollback_legacy_snapshot(&mut restored) {
                body = restored;
            } else {
                return Err("No original label snapshot is stored for this template".into());
            }
        }
    }
    let existing_raw = jobs::load_template_raw(repo, &layout_id).await.ok();
    if body.get("options").is_none() {
        if let Some(existing) = existing_raw.as_ref() {
            body["options"] = existing.get("options").cloned().unwrap_or(json!({}));
        }
    }
    if body.get("options").and_then(|o| o.get("legacy_label_snapshot")).is_none() {
        if let Some(existing) = existing_raw.as_ref() {
            if existing.get("options").and_then(|o| o.get("legacy_label_snapshot")).is_some() {
                body["options"]["legacy_label_snapshot"] = existing["options"]["legacy_label_snapshot"].clone();
            } else {
                let mut snapshot_src = existing.clone();
                crate::printing::convert::ensure_legacy_snapshot(&mut snapshot_src);
                if body.get("options").is_none() {
                    body["options"] = json!({});
                }
                body["options"]["legacy_label_snapshot"] = snapshot_src["options"]["legacy_label_snapshot"].clone();
            }
        } else {
            crate::printing::convert::ensure_legacy_snapshot(&mut body);
        }
    }
    let mut field_keys = std::collections::HashMap::new();
    if let Some(tid) = body.get("table_id").and_then(Value::as_str) {
        if let Ok(rows) = q(repo, "SELECT id, field_key FROM data_fields WHERE table_id = ?1", &[DVal::t(tid)]).await {
            for row in rows {
                field_keys.insert(row[0].s(), row[1].s());
            }
        }
    }
    crate::printing::convert::convert_legacy_label(&mut body, &field_keys);
    let name = body.get("name").and_then(Value::as_str).unwrap_or("Label").to_string();
    let widgets_json = body.get("widgets").cloned().unwrap_or(json!([]));
    let mut widgets = Vec::new();
    if let Some(list) = widgets_json.as_array() {
        for w in list {
            let raw_type = w.get("widget_type").or(w.get("type")).and_then(Value::as_str).unwrap_or("text");
            let canonical = crate::printing::convert::canonical_label_type(raw_type);
            let widget_type = match crate::widget_registry::resolve(canonical) {
                Some(info) => info.widget_type.clone(),
                None => crate::models::WidgetType::Text,
            };
            let props = w.get("props").cloned().unwrap_or(json!({}));
            if let Err(message) = crate::code_symbol::validate_code_props(canonical, &props, None) {
                return Err(message);
            }
            widgets.push(crate::models::Widget {
                id: w.get("id").and_then(Value::as_str).unwrap_or("w").to_string(),
                widget_type,
                x: w.get("x").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                y: w.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                w: w.get("w").and_then(Value::as_f64).unwrap_or(10.0) as f32,
                h: w.get("h").and_then(Value::as_f64).unwrap_or(10.0) as f32,
                z: w.get("z").and_then(Value::as_i64).unwrap_or(1) as i32,
                props,
            });
        }
    }
    let existing = repo.get_layout(&layout_id).await?;
    let layout = crate::models::Layout {
        id: layout_id.clone(), name, widgets, interactive: false, canvas_orientation: "portrait".into(),
        folder_id: None, page_type: "single".into(), timing_mode: "global".into(), duration: 15, shuffle: false,
        items: vec![], created_at: existing.as_ref().map(|l| l.created_at.clone()).unwrap_or(stamp.clone()),
        updated_at: stamp.clone(), data_capture: None, interactive_theme: None, kind: "label".into(),
        publish_at: existing.as_ref().and_then(|layout| layout.publish_at.clone()),
        expires_at: existing.as_ref().and_then(|layout| layout.expires_at.clone()),
    };
    repo.save_layout(&layout).await?;
    let size_id = body.get("size_id").and_then(Value::as_str).unwrap_or("dk-1201");
    let table_id = body.get("table_id").and_then(Value::as_str);
    let rotation = body.get("rotation").and_then(Value::as_i64).unwrap_or(0);
    let monochrome = body.get("monochrome_preview").and_then(Value::as_bool).unwrap_or(true);
    x(repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, continuous_length_mm, monochrome_preview, options_json, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,CAST(?6 AS text)::double precision,(?9='true'),?7,?8,?8) ON CONFLICT (layout_id) DO UPDATE SET table_id=EXCLUDED.table_id, size_id=EXCLUDED.size_id, rotation=EXCLUDED.rotation, length_mode=EXCLUDED.length_mode, continuous_length_mm=EXCLUDED.continuous_length_mm, monochrome_preview=EXCLUDED.monochrome_preview, options_json=EXCLUDED.options_json, updated_at=EXCLUDED.updated_at", &[
        DVal::t(&layout_id), DVal::ot(table_id), DVal::t(size_id), DVal::i(rotation),
        DVal::t(body.get("length_mode").and_then(Value::as_str).unwrap_or("fixed")),
        DVal::ot(body.get("continuous_length_mm").and_then(Value::as_f64).map(|v| v.to_string()).as_deref()),
        DVal::t(body.get("options").cloned().unwrap_or(json!({})).to_string()), DVal::t(&stamp),
        DVal::t(if monochrome { "true" } else { "false" }),
    ]).await?;
    x(repo, "DELETE FROM label_bindings WHERE layout_id=?1", &[DVal::t(&layout_id)]).await?;
    let derived = crate::printing::convert::bindings_from_widgets(body.get("widgets").unwrap_or(&json!([])));
    let bindings = body.get("bindings").and_then(Value::as_array).cloned().unwrap_or_else(|| derived.as_array().cloned().unwrap_or_default());
    let bindings = if bindings.is_empty() { derived.as_array().cloned().unwrap_or_default() } else { bindings };
    for b in &bindings {
        x(repo, "INSERT INTO label_bindings (layout_id, widget_id, source, field_id, builtin_key, format, prefix) VALUES (?1,?2,?3,?4,?5,?6,?7)", &[
            DVal::t(&layout_id), DVal::t(b.get("widget_id").and_then(Value::as_str).unwrap_or("")),
            DVal::t(b.get("source").and_then(Value::as_str).unwrap_or("field")),
            DVal::ot(b.get("field_id").and_then(Value::as_str)), DVal::ot(b.get("builtin_key").and_then(Value::as_str)),
            DVal::ot(b.get("format").and_then(Value::as_str)), DVal::ot(b.get("prefix").and_then(Value::as_str)),
        ]).await?;
    }
    let _ = actor;
    jobs::load_template(repo, &layout_id).await
}

#[derive(Deserialize)]
struct AutoGen {
    table_id: String,
    field_ids: Vec<String>,
    title: Option<String>,
    show_datetime: Option<bool>,
    validity_text: Option<String>,
    qr: Option<bool>,
    logo: Option<bool>,
    size_id: Option<String>,
    name: Option<String>,
}

async fn auto_generate(State(repo): State<ClientRepository>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<AutoGen>) -> Response {
    let _ = store::ensure_ready(&repo).await;
    let fields = q(&repo, "SELECT id, field_key, label FROM data_fields WHERE table_id=?1 ORDER BY position", &[DVal::t(&body.table_id)]).await.unwrap_or_default();
    let size_id = body.size_id.clone().unwrap_or_else(|| "dk-1201".into());
    let size = store::get_size(&repo, &size_id).await.ok().flatten();
    let tall = size.as_ref().map(|s| s["printable_l"].as_i64().unwrap_or(991) > s["printable_w"].as_i64().unwrap_or(306)).unwrap_or(true);
    let rotation = if tall { 0 } else { 90 };
    let mut widgets = Vec::new();
    let mut bindings = Vec::new();
    let mut y: f32 = 3.0;
    if body.logo.unwrap_or(false) {
        widgets.push(json!({"id":"logo","widget_type":"image","x":4.0,"y":y,"w":20.0,"h":10.0,"z":1,"props":{"dither":true}}));
        y += 11.0;
    }
    if let Some(title) = body.title.clone().filter(|s| !s.is_empty()) {
        widgets.push(json!({"id":"title","widget_type":"text","x":4.0,"y":y,"w":92.0,"h":10.0,"z":2,"props":{"text": title, "font_size": 22, "align":"center", "bold": true}}));
        y += 12.0;
    }
    let selected: Vec<_> = fields.iter().filter(|f| body.field_ids.iter().any(|id| id == &f[0].s())).collect();
    for (i, field) in selected.iter().enumerate() {
        let id = format!("f{i}");
        let h = if i == 0 { 14.0 } else { 9.0 };
        widgets.push(json!({"id": id, "widget_type":"text","x":4.0,"y":y,"w": if body.qr.unwrap_or(false) {70.0} else {92.0},"h":h,"z": 3+i as i32,
            "props":{"source":"field","field_key": field[1].s(), "prefix": if i==0 {"".to_string()} else {format!("{}: ", field[2].s())}, "font_size": if i==0 {26} else {16}, "autofit": true, "bold": i==0}}));
        let prefix = if i == 0 { String::new() } else { format!("{}: ", field[2].s()) };
        bindings.push(json!({"widget_id": id, "source":"field", "field_id": field[0].s(), "prefix": prefix}));
        y += h + 1.5;
    }
    if body.show_datetime.unwrap_or(true) {
        widgets.push(json!({"id":"when","widget_type":"text","x":4.0,"y":y.min(82.0),"w":70.0,"h":8.0,"z":20,"props":{"source":"builtin","builtin_key":"submitted_at","format":"short_datetime","font_size":14}}));
        bindings.push(json!({"widget_id":"when","source":"builtin","builtin_key":"submitted_at","format":"short_datetime"}));
    }
    if let Some(valid) = body.validity_text.clone().filter(|s| !s.is_empty()) {
        widgets.push(json!({"id":"valid","widget_type":"text","x":4.0,"y":90.0,"w":92.0,"h":8.0,"z":21,"props":{"text": valid, "font_size": 14, "align":"center", "bold": true}}));
    }
    if body.qr.unwrap_or(false) {
        widgets.push(json!({"id":"qr","widget_type":"qr","x":74.0,"y":70.0,"w":22.0,"h":18.0,"z":22,"props":{"source":"builtin","builtin_key":"record_id"}}));
        bindings.push(json!({"widget_id":"qr","source":"builtin","builtin_key":"record_id"}));
    }
    let payload = json!({
        "name": body.name.unwrap_or_else(|| "Auto label".into()),
        "table_id": body.table_id,
        "size_id": size_id,
        "rotation": rotation,
        "widgets": widgets,
        "bindings": bindings,
    });
    match save_template(&repo, None, payload, principal.as_ref().map(|p| p.username.as_str())).await {
        Ok(t) => {
            audit(&repo, principal.as_ref().map(|p| &p.0), "label_template.auto_generate", t["layout_id"].as_str(), json!({"table_id": t["table_id"]})).await;
            (StatusCode::CREATED, Json(t)).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn preview_template(State(repo): State<ClientRepository>, Path(id): Path<String>, Json(body): Json<Value>) -> Response {
    let template = match jobs::load_template(&repo, &id).await { Ok(t) => t, Err(_) => return err(StatusCode::NOT_FOUND, "Label template not found") };
    let size_id = template["size_id"].as_str().unwrap_or("dk-1201");
    let size = match store::get_size(&repo, size_id).await { Ok(Some(s)) => s, _ => return err(StatusCode::BAD_REQUEST, "Label size missing") };
    let sample = body.get("sample").and_then(Value::as_bool).unwrap_or(body.get("record_id").is_none());
    match jobs::render_template_preview(&repo, &template, &size, template["table_id"].as_str(), body.get("record_id").and_then(Value::as_str), sample).await {
        Ok(png) => Response::builder().status(200).header(header::CONTENT_TYPE, "image/png").header(header::CACHE_CONTROL, "no-store").body(Body::from(png)).unwrap(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn get_triggers(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Response {
    let rows = q(&repo, "SELECT id, template_id, event, target, printer_id, copies, enabled::int FROM print_triggers WHERE layout_id=?1", &[DVal::t(&id)]).await.unwrap_or_default();
    Json(json!({"triggers": rows.iter().map(|r| json!({
        "id": r[0].s(), "template_id": r[1].s(), "event": r[2].s(), "target": r[3].s(),
        "printer_id": r[4].text(), "copies": r[5].int(), "enabled": store::truthy(&r[6]),
    })).collect::<Vec<_>>() })).into_response()
}

async fn put_triggers(State(repo): State<ClientRepository>, Path(id): Path<String>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<Value>) -> Response {
    let _ = x(&repo, "DELETE FROM print_triggers WHERE layout_id=?1", &[DVal::t(&id)]).await;
    if let Some(list) = body.get("triggers").and_then(Value::as_array) {
        for t in list {
            let stamp = now();
            let _ = x(&repo, "INSERT INTO print_triggers (id, layout_id, template_id, event, target, printer_id, copies, enabled, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,(?8='true'),?9,?9)", &[
                DVal::t(store::new_id()), DVal::t(&id), DVal::t(t.get("template_id").and_then(Value::as_str).unwrap_or("")),
                DVal::t(t.get("event").and_then(Value::as_str).unwrap_or("submit")),
                DVal::t(t.get("target").and_then(Value::as_str).unwrap_or("same_client")),
                DVal::ot(t.get("printer_id").and_then(Value::as_str)),
                DVal::i(t.get("copies").and_then(Value::as_i64).unwrap_or(1).clamp(1, 5)),
                DVal::t(if t.get("enabled").and_then(Value::as_bool).unwrap_or(true) {"true"} else {"false"}),
                DVal::t(&stamp),
            ]).await;
        }
    }
    audit(&repo, principal.as_ref().map(|p| &p.0), "print_trigger.update", Some(&id), json!({})).await;
    get_triggers(State(repo), Path(id)).await
}

async fn list_jobs(State(repo): State<ClientRepository>, Query(qmap): Query<HashMap<String, String>>) -> Response {
    let printer = qmap.get("printer").cloned().unwrap_or_default();
    let rows = if printer.is_empty() {
        q(&repo, "SELECT id, printer_id, client_id, template_id, trigger, status, error_code, error_text, created_at, finished_at, reprint_of, requested_by, record_id FROM print_jobs ORDER BY created_at DESC LIMIT 200", &[]).await
    } else {
        q(&repo, "SELECT id, printer_id, client_id, template_id, trigger, status, error_code, error_text, created_at, finished_at, reprint_of, requested_by, record_id FROM print_jobs WHERE printer_id=?1 ORDER BY created_at DESC LIMIT 200", &[DVal::t(&printer)]).await
    };
    match rows {
        Ok(rows) => Json(json!({"jobs": rows.iter().map(|j| json!({
            "id": j[0].s(), "printer_id": j[1].text(), "client_id": j[2].text(), "template_id": j[3].text(),
            "trigger": j[4].s(), "status": j[5].s(), "error_code": j[6].text(), "error_text": j[7].text(),
            "created_at": j[8].s(), "finished_at": j[9].text(), "reprint_of": j[10].text(),
            "requested_by": j[11].text(), "record_id": j[12].text(),
        })).collect::<Vec<_>>() })).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn create_job(State(repo): State<ClientRepository>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<Value>) -> Response {
    let template_id = body.get("template_id").and_then(Value::as_str).unwrap_or("").to_string();
    match jobs::enqueue(&repo, Enqueue {
        template_id,
        table_id: body.get("table_id").and_then(Value::as_str).map(str::to_string),
        record_id: body.get("record_id").and_then(Value::as_str).map(str::to_string),
        trigger: "dashboard".into(),
        reprint_of: None,
        copies: body.get("copies").and_then(Value::as_i64).unwrap_or(1),
        requested_by: principal.as_ref().map(|p| p.username.clone()),
        submitting_client: None,
        printer_id: body.get("printer_id").and_then(Value::as_str).map(str::to_string),
        sample: body.get("record_id").is_none(),
    }).await {
        Ok(job) => {
            audit(&repo, principal.as_ref().map(|p| &p.0), "print_job.create", job["job_id"].as_str(), json!({"trigger":"dashboard"})).await;
            Json(job).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn reprint_job(State(repo): State<ClientRepository>, Path(id): Path<String>, principal: Option<Extension<AuthenticatedPrincipal>>) -> Response {
    let rows = q(&repo, "SELECT template_id, table_id, record_id, printer_id, copies FROM print_jobs WHERE id=?1", &[DVal::t(&id)]).await.unwrap_or_default();
    let Some(r) = rows.first() else { return err(StatusCode::NOT_FOUND, "Print job not found"); };
    match jobs::enqueue(&repo, Enqueue {
        template_id: r[0].s(),
        table_id: r[1].text(),
        record_id: r[2].text(),
        trigger: "reprint".into(),
        reprint_of: Some(id.clone()),
        copies: r[4].int().unwrap_or(1),
        requested_by: principal.as_ref().map(|p| p.username.clone()),
        submitting_client: None,
        printer_id: r[3].text(),
        sample: r[2].text().is_none(),
    }).await {
        Ok(job) => {
            audit(&repo, principal.as_ref().map(|p| &p.0), "print_job.reprint", Some(&id), json!({"new_job": job["job_id"]})).await;
            Json(job).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn get_settings(State(repo): State<ClientRepository>) -> Response {
    match store::settings(&repo).await {
        Ok(s) => Json(s).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn put_settings(State(repo): State<ClientRepository>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<Value>) -> Response {
    let hours = body.get("image_retain_hours").and_then(Value::as_i64).unwrap_or(0).clamp(0, 24);
    let days = body.get("history_retain_days").and_then(Value::as_i64).unwrap_or(30).clamp(1, 365);
    let hold = body.get("mismatch_hold").and_then(Value::as_bool).unwrap_or(true);
    let ttl = body.get("job_ttl_seconds").and_then(Value::as_i64).unwrap_or(120).clamp(30, 600);
    let _ = store::ensure_ready(&repo).await;
    let _ = x(&repo, "UPDATE print_settings SET image_retain_hours=?1, history_retain_days=?2, mismatch_hold=(?3='true'), job_ttl_seconds=?4, updated_at=?5 WHERE id=1", &[
        DVal::i(hours), DVal::i(days), DVal::t(if hold {"true"} else {"false"}), DVal::i(ttl), DVal::t(now()),
    ]).await;
    audit(&repo, principal.as_ref().map(|p| &p.0), "print_settings.update", None, json!({"image_retain_hours": hours, "history_retain_days": days})).await;
    get_settings(State(repo)).await
}

#[derive(Deserialize)]
struct TokenQuery { token: Option<String> }

async fn kiosk_status(State(repo): State<ClientRepository>, Path(id): Path<String>, Query(query): Query<TokenQuery>) -> Response {
    let token = query.token.unwrap_or_default();
    let rows = q(&repo, "SELECT status, error_code, kiosk_token_hash, kiosk_token_expires_at FROM print_jobs WHERE id=?1", &[DVal::t(&id)]).await.unwrap_or_default();
    let Some(r) = rows.first() else { return err(StatusCode::NOT_FOUND, "Print job not found"); };
    if r[2].s() != jobs::hash_token(&token) {
        return err(StatusCode::UNAUTHORIZED, "invalid print token");
    }
    Json(jobs::kiosk_public_status(&r[0].s(), r[1].text().as_deref())).into_response()
}

async fn client_report(State(repo): State<ClientRepository>, Path(id): Path<String>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if require_client_command_token(&repo, &id, &headers).await.is_err() {
        return err(StatusCode::UNAUTHORIZED, "client authentication token required");
    }
    let _ = store::ensure_ready(&repo).await;
    let stamp = now();
    if let Some(list) = body.get("printers").and_then(Value::as_array) {
        for p in list {
            let serial = p.get("serial").and_then(Value::as_str).unwrap_or("").to_string();
            if serial.is_empty() { continue; }
            let width = p.get("media_width_mm").and_then(Value::as_i64).unwrap_or(0) as i32;
            let length = p.get("media_length_mm").and_then(Value::as_i64).unwrap_or(0) as i32;
            let media = p.get("media_type").and_then(Value::as_str).unwrap_or("");
            let detected = catalog::match_detected(width, length, media).map(|s| s.id);
            let existing = q(&repo, "SELECT id FROM printers WHERE client_id=?1 AND serial=?2", &[DVal::t(&id), DVal::t(&serial)]).await.unwrap_or_default();
            if let Some(row) = existing.first() {
                let _ = x(&repo, "UPDATE printers SET model=?2, vendor_id=?3, product_id=?4, status=?5, detected_width_mm=?6, detected_length_mm=?7, detected_media_type=?8, detected_size_id=?9, last_seen=?10, last_error=?11, editor_lite_hint=(?12='true'), updated_at=?10 WHERE id=?1", &[
                    DVal::t(row[0].s()), DVal::ot(p.get("model").and_then(Value::as_str)), DVal::ot(p.get("vendor_id").and_then(Value::as_str)),
                    DVal::ot(p.get("product_id").and_then(Value::as_str)), DVal::t(p.get("status").and_then(Value::as_str).unwrap_or("ready")),
                    DVal::i(width as i64), DVal::i(length as i64), DVal::t(media), DVal::ot(detected), DVal::t(&stamp),
                    DVal::ot(p.get("error").and_then(Value::as_str)),
                    DVal::t(if p.get("editor_lite").and_then(Value::as_bool).unwrap_or(false) {"true"} else {"false"}),
                ]).await;
            } else {
                // Discovery only stores a report cache row keyed as unadded? Keep discovered printers in a lightweight way:
                // auto-create is NOT done; admin must add. Store last report on scan completion only.
            }
            let _ = x(&repo, "UPDATE printer_scan_requests SET completed_at=?2 WHERE client_id=?1 AND completed_at IS NULL", &[DVal::t(&id), DVal::t(&stamp)]).await;
        }
        // Persist discovered devices for the add flow.
        let _ = DISCOVERED.lock().map(|mut map| { map.insert(id.clone(), body.clone()); });
    }
    Json(json!({"ok": true})).into_response()
}

static DISCOVERED: std::sync::Mutex<std::collections::BTreeMap<String, Value>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

async fn client_discovered(State(repo): State<ClientRepository>, Path(_id): Path<String>) -> Response {
    list_discovered(State(repo)).await
}

async fn list_discovered(State(_repo): State<ClientRepository>) -> Response {
    let map = DISCOVERED.lock().ok().map(|m| m.clone()).unwrap_or_default();
    Json(json!({"clients": map})).into_response()
}

async fn client_next_job(State(repo): State<ClientRepository>, Path(id): Path<String>, headers: HeaderMap, Query(query): Query<HashMap<String, String>>) -> Response {
    if require_client_command_token(&repo, &id, &headers).await.is_err() {
        return err(StatusCode::UNAUTHORIZED, "client authentication token required");
    }
    let wait = query.get("wait").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0).min(25);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait);
    loop {
        match jobs::claim_next(&repo, &id).await {
            Ok(Some(job)) => return Json(job).into_response(),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    return StatusCode::NO_CONTENT.into_response();
                }
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            }
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
        }
    }
}

async fn client_job_status(State(repo): State<ClientRepository>, Path((id, job)): Path<(String, String)>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if require_client_command_token(&repo, &id, &headers).await.is_err() {
        return err(StatusCode::UNAUTHORIZED, "client authentication token required");
    }
    let rows = q(&repo, "SELECT client_id, printer_id, raster_path, status FROM print_jobs WHERE id=?1", &[DVal::t(&job)]).await.unwrap_or_default();
    let Some(r) = rows.first() else { return err(StatusCode::NOT_FOUND, "Print job not found"); };
    if r[0].s() != id {
        return err(StatusCode::FORBIDDEN, "job belongs to another client");
    }
    let status = body.get("status").and_then(Value::as_str).unwrap_or("failed");
    let allowed = ["printing", "printed", "failed"];
    if !allowed.contains(&status) {
        return err(StatusCode::BAD_REQUEST, "invalid status");
    }
    let finished = if matches!(status, "printed" | "failed") { Some(now()) } else { None };
    let _ = x(&repo, "UPDATE print_jobs SET status=?2, error_code=?3, error_text=?4, finished_at=COALESCE(?5, finished_at) WHERE id=?1", &[
        DVal::t(&job), DVal::t(status), DVal::ot(body.get("error_code").and_then(Value::as_str)),
        DVal::ot(body.get("error_text").and_then(Value::as_str).map(|s| if s.len() > 200 { &s[..200] } else { s })),
        DVal::ot(finished.as_deref()),
    ]).await;
    if let Some(printer_id) = r[1].text() {
        let _ = x(&repo, "UPDATE printers SET last_print_result=?2, last_error=?3, last_seen=?4, status=?5 WHERE id=?1", &[
            DVal::t(&printer_id), DVal::t(status), DVal::ot(body.get("error_code").and_then(Value::as_str)), DVal::t(now()),
            DVal::t(if status == "failed" { body.get("error_code").and_then(Value::as_str).unwrap_or("failed") } else { "ready" }),
        ]).await;
    }
    if matches!(status, "printed" | "failed") {
        let settings = store::settings(&repo).await.unwrap_or(json!({"image_retain_hours": 0}));
        if settings["image_retain_hours"].as_i64().unwrap_or(0) == 0 {
            if let Some(path) = r[2].text() { store::delete_png(&path); }
            let _ = x(&repo, "UPDATE print_jobs SET raster_path=NULL WHERE id=?1", &[DVal::t(&job)]).await;
        }
    }
    Json(json!({"ok": true})).into_response()
}

async fn client_submit_job(State(repo): State<ClientRepository>, Path(id): Path<String>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if require_client_command_token(&repo, &id, &headers).await.is_err() {
        return err(StatusCode::UNAUTHORIZED, "client authentication token required");
    }
    match jobs::enqueue(&repo, Enqueue {
        template_id: body.get("template_id").and_then(Value::as_str).unwrap_or("").into(),
        table_id: body.get("table_id").and_then(Value::as_str).map(str::to_string),
        record_id: body.get("record_id").and_then(Value::as_str).map(str::to_string),
        trigger: "dashboard".into(),
        reprint_of: None,
        copies: 1,
        requested_by: Some(id.clone()),
        submitting_client: Some(id.clone()),
        printer_id: body.get("printer_id").and_then(Value::as_str).map(str::to_string),
        sample: false,
    }).await {
        Ok(job) => Json(job).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn client_print_requests(State(repo): State<ClientRepository>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    if require_client_command_token(&repo, &id, &headers).await.is_err() {
        return err(StatusCode::UNAUTHORIZED, "client authentication token required");
    }
    let rows = q(&repo, "SELECT id, requested_at FROM printer_scan_requests WHERE client_id=?1 AND completed_at IS NULL ORDER BY requested_at", &[DVal::t(&id)]).await.unwrap_or_default();
    Json(json!({"scan": !rows.is_empty(), "requests": rows.iter().map(|r| json!({"id": r[0].s(), "requested_at": r[1].s()})).collect::<Vec<_>>() })).into_response()
}

use std::collections::HashMap;
