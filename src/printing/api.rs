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
        .route("/api/printers/probe", post(probe_printer))
        .route("/api/printers/{id}", get(get_printer).patch(patch_printer).delete(delete_printer))
        .route("/api/printers/{id}/test-print", post(test_print))
        .route("/api/label-templates", get(list_templates).post(create_template))
        .route("/api/label-templates/auto-generate", post(auto_generate))
        .route("/api/label-templates/{id}", get(get_template).patch(patch_template).delete(delete_template))
        .route("/api/label-templates/{id}/duplicate", post(duplicate_template))
        .route("/api/label-templates/{id}/preview", post(preview_template))
        .route("/api/layouts/{id}/print-triggers", get(get_triggers).put(put_triggers))
        .route("/api/data/print-label", post(kiosk_print_label))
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
    let paper_color = if catalog::is_office_size_kind(&body.kind) { "color" } else { "black" };
    if let Err(e) = x(&repo, "INSERT INTO label_sizes (id,name,dk_code,kind,width_mm,length_mm,default_length_mm,dots_total_w,dots_total_l,printable_w,printable_l,margin_top,margin_bottom,margin_left,margin_right,color,builtin,verified,notes,created_by,created_at,updated_at) VALUES (?1,?2,?3,?4,CAST(?5 AS text)::double precision,CAST(?6 AS text)::double precision,CAST(?7 AS text)::double precision,?8,?9,?10,?11,?12,?13,?14,?15,?19,false,false,?16,?17,?18,?18)", &[
        DVal::t(&id), DVal::t(&body.name), DVal::ot(body.dk_code.as_deref()), DVal::t(&body.kind),
        DVal::t(body.width_mm.to_string()), DVal::ot(body.length_mm.map(|v| v.to_string()).as_deref()),
        DVal::ot(body.default_length_mm.map(|v| v.to_string()).as_deref()),
        DVal::i(dots_w as i64), DVal::i(dots_l as i64), DVal::i(printable_w as i64), DVal::i(printable_l as i64),
        DVal::i(margins.0 as i64), DVal::i(margins.1 as i64), DVal::i(margins.2 as i64), DVal::i(margins.3 as i64),
        DVal::ot(body.notes.as_deref()), DVal::ot(principal.as_ref().map(|p| p.username.as_str())), DVal::t(&stamp),
        DVal::t(paper_color),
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
    kind: Option<String>,
    connection: Option<String>,
    uri: Option<String>,
    capabilities: Option<Value>,
}

async fn add_printer(State(repo): State<ClientRepository>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<AddPrinter>) -> Response {
    let _ = store::ensure_ready(&repo).await;
    let existing = q(&repo, "SELECT id FROM printers WHERE client_id=?1 AND serial=?2", &[DVal::t(&body.client_id), DVal::t(&body.serial)]).await.unwrap_or_default();
    if let Some(row) = existing.first() {
        return jobs::get_printer(&repo, &row[0].s()).await.ok().flatten().map(|p| Json(p).into_response()).unwrap_or_else(|| err(StatusCode::INTERNAL_SERVER_ERROR, "printer missing"));
    }
    let kind = crate::printing::normalize_printer_kind(body.kind.as_deref().unwrap_or(crate::printing::PRINTER_KIND_QL));
    let id = store::new_id();
    let stamp = now();
    if kind == crate::printing::PRINTER_KIND_STANDARD {
        let uri = match body.uri.as_deref().map(crate::printing::ipp::validate_printer_uri) {
            Some(Ok(uri)) => uri,
            Some(Err(e)) => return err(StatusCode::BAD_REQUEST, e),
            None => return err(StatusCode::BAD_REQUEST, "standard printers need an ipp or ipps URI"),
        };
        let connection = match body.connection.as_deref().unwrap_or("network") {
            "usb" => "usb",
            _ => "network",
        };
        let capabilities = crate::printing::ipp::capabilities_from_report(body.capabilities.as_ref().unwrap_or(&json!({})));
        let default_media = crate::printing::ipp::media_default(&capabilities);
        let color = capabilities["color_supported"].as_bool().unwrap_or(false);
        let duplex = capabilities["duplex_supported"].as_bool().unwrap_or(false);
        if let Err(e) = x(&repo, "INSERT INTO printers (id, client_id, connection, model, serial, status, auto_cut, cut_every, enabled, kind, uri, capabilities_json, default_media, color_supported, duplex_supported, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,'offline',false,1,true,?6,?7,?8,?9,(?10='true'),(?11='true'),?12,?12)", &[
            DVal::t(&id), DVal::t(&body.client_id), DVal::t(connection),
            DVal::ot(body.model.as_deref()), DVal::t(&body.serial),
            DVal::t(kind), DVal::t(&uri), DVal::t(capabilities.to_string()), DVal::t(default_media),
            DVal::t(if color { "true" } else { "false" }), DVal::t(if duplex { "true" } else { "false" }),
            DVal::t(&stamp),
        ]).await { return err(StatusCode::INTERNAL_SERVER_ERROR, e); }
    } else if let Err(e) = x(&repo, "INSERT INTO printers (id, client_id, connection, vendor_id, product_id, model, serial, status, auto_cut, cut_every, enabled, kind, created_at, updated_at) VALUES (?1,?2,'usb',?3,?4,?5,?6,'offline',true,1,true,?7,?8,?8)", &[
        DVal::t(&id), DVal::t(&body.client_id), DVal::ot(body.vendor_id.as_deref().or(Some(catalog::QL800_VENDOR))),
        DVal::ot(body.product_id.as_deref()), DVal::ot(body.model.as_deref().or(Some("QL-800"))), DVal::t(&body.serial),
        DVal::t(crate::printing::PRINTER_KIND_QL), DVal::t(&stamp),
    ]).await { return err(StatusCode::INTERNAL_SERVER_ERROR, e); }
    audit(&repo, principal.as_ref().map(|p| &p.0), "printer.add", Some(&id), json!({"client_id": body.client_id, "serial": body.serial, "kind": kind})).await;
    jobs::get_printer(&repo, &id).await.ok().flatten().map(|p| (StatusCode::CREATED, Json(p)).into_response()).unwrap_or_else(|| err(StatusCode::INTERNAL_SERVER_ERROR, "printer missing"))
}

#[derive(Deserialize)]
struct ProbeBody { client_id: String, host: String }

async fn probe_printer(State(repo): State<ClientRepository>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<ProbeBody>) -> Response {
    let host = match crate::printing::ipp::validate_printer_host(&body.host) {
        Ok(host) => host,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    if body.client_id.trim().is_empty() {
        return err(StatusCode::BAD_REQUEST, "choose the player that can reach this printer");
    }
    let stamp = now();
    if let Err(e) = x(&repo, "INSERT INTO printer_probe_requests (id, client_id, host, requested_at, requested_by) VALUES (?1,?2,?3,?4,?5)", &[
        DVal::t(store::new_id()), DVal::t(&body.client_id), DVal::t(&host), DVal::t(&stamp),
        DVal::ot(principal.as_ref().map(|p| p.username.as_str())),
    ]).await { return err(StatusCode::INTERNAL_SERVER_ERROR, e); }
    audit(&repo, principal.as_ref().map(|p| &p.0), "printer.probe", Some(&body.client_id), json!({"host": host})).await;
    Json(json!({"requested": true, "client_id": body.client_id, "host": host})).into_response()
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
    let printer = jobs::get_printer(&repo, &id).await.ok().flatten();
    let standard = printer.as_ref().map(|p| crate::printing::normalize_printer_kind(p["kind"].as_str().unwrap_or("ql")) == crate::printing::PRINTER_KIND_STANDARD).unwrap_or(false);
    if let Some(v) = body.get("override_size_id") {
        if let Some(size_id) = v.as_str().filter(|s| !s.is_empty()) {
            if let Some(size) = store::get_size(&repo, size_id).await.ok().flatten() {
                let office = catalog::is_office_size_kind(size["kind"].as_str().unwrap_or(""));
                if standard && !office {
                    return err(StatusCode::BAD_REQUEST, "standard printers can only use page or sheet sizes");
                }
                if !standard && office {
                    return err(StatusCode::BAD_REQUEST, "QL printers can only use DK roll sizes");
                }
            }
        }
        let _ = x(&repo, "UPDATE printers SET override_size_id=?2, updated_at=?3 WHERE id=?1", &[DVal::t(&id), DVal::ot(v.as_str()), DVal::t(now())]).await;
    }
    if let Some(v) = body.get("sheet_cursor").and_then(Value::as_i64) {
        let _ = x(&repo, "UPDATE printers SET sheet_cursor=?2, updated_at=?3 WHERE id=?1", &[DVal::t(&id), DVal::i(v.max(0)), DVal::t(now())]).await;
    }
    if let Some(v) = body.get("default_media").and_then(Value::as_str) {
        let media = if v.eq_ignore_ascii_case("a4") { "a4" } else { "letter" };
        let _ = x(&repo, "UPDATE printers SET default_media=?2, updated_at=?3 WHERE id=?1", &[DVal::t(&id), DVal::t(media), DVal::t(now())]).await;
    }
    if let Some(v) = body.get("print_color").and_then(Value::as_bool) {
        let _ = x(&repo, "UPDATE printers SET print_color=(?2='true'), updated_at=?3 WHERE id=?1", &[DVal::t(&id), DVal::t(if v { "true" } else { "false" }), DVal::t(now())]).await;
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
    let template_id = match crate::printing::test_label::template_for_test_print(&repo, &printer).await {
        Ok(id) => id,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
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
    let size_id_for_color = body.get("size_id").and_then(Value::as_str).unwrap_or("dk-1201");
    let paper_color = store::get_size(repo, size_id_for_color)
        .await
        .ok()
        .flatten()
        .and_then(|size| size.get("color").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    let monochrome = !crate::printing::catalog::prints_color(&paper_color);
    if let Some(list) = widgets_json.as_array() {
        for w in list {
            let raw_type = w.get("widget_type").or(w.get("type")).and_then(Value::as_str).unwrap_or("text");
            let canonical = crate::printing::convert::canonical_label_type(raw_type);
            let widget_type = match crate::widget_registry::resolve(canonical) {
                Some(info) => info.widget_type.clone(),
                None => crate::models::WidgetType::Text,
            };
            let props = w.get("props").cloned().unwrap_or(json!({}));
            if let Err(message) = crate::code_symbol::validate_code_props_with_mode(canonical, &props, None, monochrome) {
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
    if catalog::is_office_size_kind(size["kind"].as_str().unwrap_or("")) {
        let opts = crate::printing::office::OfficeRenderOpts {
            color_supported: body.get("color_supported").and_then(Value::as_bool),
            start_index: body.get("start_index").and_then(Value::as_i64).unwrap_or(0),
            copies: body.get("copies").and_then(Value::as_i64).unwrap_or(1),
        };
        let pdf = body.get("format").and_then(Value::as_str) == Some("pdf");
        return match jobs::render_office_preview(&repo, &template, &size, template["table_id"].as_str(), body.get("record_id").and_then(Value::as_str), sample, &opts, pdf).await {
            Ok((bytes, mime)) => Response::builder().status(200).header(header::CONTENT_TYPE, mime).header(header::CACHE_CONTROL, "no-store").body(Body::from(bytes)).unwrap(),
            Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
        };
    }
    match jobs::render_template_preview(&repo, &template, &size, template["table_id"].as_str(), body.get("record_id").and_then(Value::as_str), sample).await {
        Ok(png) => Response::builder().status(200).header(header::CONTENT_TYPE, "image/png").header(header::CACHE_CONTROL, "no-store").body(Body::from(png)).unwrap(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn get_triggers(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Response {
    let rows = q(&repo, "SELECT id, template_id, event, target, printer_id, copies, enabled::int FROM print_triggers WHERE layout_id=?1 ORDER BY created_at, id", &[DVal::t(&id)]).await.unwrap_or_default();
    Json(json!({"triggers": rows.iter().map(|r| json!({
        "id": r[0].s(), "template_id": r[1].s(), "event": r[2].s(), "target": r[3].s(),
        "printer_id": r[4].text(), "copies": r[5].int(), "enabled": store::truthy(&r[6]),
    })).collect::<Vec<_>>() })).into_response()
}

fn normalize_trigger(t: &Value) -> Option<(String, String, String, Option<String>, i64, bool)> {
    let template_id = t.get("template_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if template_id.is_empty() {
        return None;
    }
    let event = t.get("event").and_then(Value::as_str).unwrap_or("submit");
    if event != "submit" {
        return None;
    }
    let target = match t.get("target").and_then(Value::as_str).unwrap_or("same_client") {
        "printer" => "printer",
        _ => "same_client",
    };
    let printer_id = t.get("printer_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if target == "printer" && printer_id.is_none() {
        return None;
    }
    let copies = jobs::clamp_copies(t.get("copies").and_then(Value::as_i64).unwrap_or(1));
    let enabled = t.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    Some((template_id, event.to_string(), target.to_string(), if target == "printer" { printer_id } else { None }, copies, enabled))
}

async fn put_triggers(State(repo): State<ClientRepository>, Path(id): Path<String>, principal: Option<Extension<AuthenticatedPrincipal>>, Json(body): Json<Value>) -> Response {
    if repo.get_layout(&id).await.ok().flatten().is_none() {
        return err(StatusCode::NOT_FOUND, "Layout not found");
    }
    let _ = x(&repo, "DELETE FROM print_triggers WHERE layout_id=?1", &[DVal::t(&id)]).await;
    if let Some(list) = body.get("triggers").and_then(Value::as_array) {
        for t in list {
            let Some((template_id, event, target, printer_id, copies, enabled)) = normalize_trigger(t) else { continue };
            let stamp = now();
            let _ = x(&repo, "INSERT INTO print_triggers (id, layout_id, template_id, event, target, printer_id, copies, enabled, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,(?8='true'),?9,?9)", &[
                DVal::t(store::new_id()), DVal::t(&id), DVal::t(&template_id),
                DVal::t(&event), DVal::t(&target),
                DVal::ot(printer_id.as_deref()),
                DVal::i(copies),
                DVal::t(if enabled {"true"} else {"false"}),
                DVal::t(&stamp),
            ]).await;
        }
    }
    audit(&repo, principal.as_ref().map(|p| &p.0), "print_trigger.update", Some(&id), json!({})).await;
    get_triggers(State(repo), Path(id)).await
}

static PRINT_LABEL_DEBOUNCE: std::sync::Mutex<std::collections::BTreeMap<String, std::time::Instant>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

fn print_label_debounced(key: &str) -> bool {
    let now = std::time::Instant::now();
    let Ok(mut map) = PRINT_LABEL_DEBOUNCE.lock() else { return false };
    map.retain(|_, at| now.duration_since(*at) < std::time::Duration::from_secs(30));
    if let Some(prev) = map.get(key) {
        if now.duration_since(*prev) < std::time::Duration::from_millis(1500) {
            return true;
        }
    }
    map.insert(key.to_string(), now);
    false
}

#[derive(Deserialize)]
struct KioskPrintBody {
    client_id: String,
    #[serde(default)]
    display_index: Option<i64>,
    layout_id: String,
    widget_id: String,
    #[serde(default)]
    record_id: Option<String>,
    #[serde(default)]
    table_id: Option<String>,
}

async fn kiosk_print_label(
    State(repo): State<ClientRepository>,
    Extension(auth): Extension<crate::auth::AuthState>,
    headers: HeaderMap,
    Json(body): Json<KioskPrintBody>,
) -> Response {
    if body.client_id.is_empty() || body.client_id.len() > 128 || body.client_id.chars().any(char::is_control) {
        return err(StatusCode::BAD_REQUEST, "invalid client_id");
    }
    if body.layout_id.is_empty() || body.layout_id.len() > 128 || body.widget_id.is_empty() || body.widget_id.len() > 128 {
        return err(StatusCode::BAD_REQUEST, "invalid layout or widget");
    }
    if let Err((code, msg)) = crate::api::require_client_or_admin_or_player(&repo, &auth, &body.client_id, body.display_index, &headers).await {
        return err(code, msg);
    }
    let Some(index) = body.display_index else {
        return err(StatusCode::BAD_REQUEST, "display_index required");
    };
    match crate::interactive_data::access::display_allows_layout(&repo, &body.client_id, index, &body.layout_id).await {
        Ok(true) => {}
        Ok(false) => return err(StatusCode::FORBIDDEN, "Layout is not assigned to this display"),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
    let layout = match repo.get_published_layout(&body.layout_id).await {
        Ok(Some(layout)) => layout,
        Ok(None) => return err(StatusCode::NOT_FOUND, "Published layout not found"),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let Some(widget) = layout.widgets.iter().find(|w| w.id == body.widget_id) else {
        return err(StatusCode::NOT_FOUND, "Print button not found");
    };
    if widget.widget_type != crate::models::WidgetType::Button {
        return err(StatusCode::BAD_REQUEST, "Widget is not a print button");
    }
    let action = widget.props.get("action").and_then(Value::as_str).unwrap_or("");
    if action != "print_label" {
        return err(StatusCode::BAD_REQUEST, "Button is not a Print label action");
    }
    let template_id = widget.props.get("print_template_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if template_id.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Print button has no label template");
    }
    let target = widget.props.get("print_target").and_then(Value::as_str).unwrap_or("same_client");
    let printer_id = widget.props.get("print_printer_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if target == "printer" && printer_id.is_none() {
        return err(StatusCode::BAD_REQUEST, "Print button has no printer");
    }
    let copies = jobs::clamp_copies(
        widget.props.get("print_copies").and_then(Value::as_i64)
            .or_else(|| widget.props.get("print_copies").and_then(Value::as_str).and_then(|s| s.parse().ok()))
            .unwrap_or(1),
    );
    let template = match jobs::load_template(&repo, &template_id).await {
        Ok(t) => t,
        Err(_) => return err(StatusCode::BAD_REQUEST, "Label template not found"),
    };
    let template_table = template["table_id"].as_str().map(str::to_string).filter(|s| !s.is_empty());
    let record_id = body.record_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if let Some(table_id) = template_table.as_deref() {
        let Some(rid) = record_id.as_deref() else {
            return err(StatusCode::BAD_REQUEST, "No record is selected to print");
        };
        if let Some(sent) = body.table_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if sent != table_id {
                return err(StatusCode::BAD_REQUEST, "Selected record is not from this label's table");
            }
        }
        let rows = q(&repo, "SELECT id FROM data_records WHERE id=?1 AND table_id=?2 AND deleted_at IS NULL", &[DVal::t(rid), DVal::t(table_id)]).await.unwrap_or_default();
        if rows.is_empty() {
            return err(StatusCode::BAD_REQUEST, "Record not found");
        }
    }
    let debounce_key = format!("{}:{}:{}", body.client_id, body.layout_id, body.widget_id);
    if print_label_debounced(&debounce_key) {
        return err(StatusCode::TOO_MANY_REQUESTS, "Please wait before printing again");
    }
    match jobs::enqueue(&repo, Enqueue {
        template_id,
        table_id: template_table.clone().or(body.table_id.clone()),
        record_id: if template_table.is_some() { record_id } else { None },
        trigger: "button".into(),
        reprint_of: None,
        copies,
        requested_by: Some(body.client_id.clone()),
        submitting_client: Some(body.client_id.clone()),
        printer_id: if target == "same_client" { None } else { printer_id },
        sample: template_table.is_none(),
    }).await {
        Ok(job) => Json(job).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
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
            let existing = q(&repo, "SELECT id, kind FROM printers WHERE client_id=?1 AND serial=?2", &[DVal::t(&id), DVal::t(&serial)]).await.unwrap_or_default();
            if let Some(row) = existing.first() {
                if crate::printing::normalize_printer_kind(&row[1].s()) == crate::printing::PRINTER_KIND_STANDARD {
                    let capabilities = crate::printing::ipp::capabilities_from_report(p);
                    let uri = p.get("uri").and_then(Value::as_str).and_then(|uri| crate::printing::ipp::validate_printer_uri(uri).ok());
                    let _ = x(&repo, "UPDATE printers SET model=?2, status=?3, uri=COALESCE(?4, uri), capabilities_json=?5, default_media=COALESCE(default_media, ?6), color_supported=(?7='true'), duplex_supported=(?8='true'), last_seen=?9, last_error=?10, updated_at=?9 WHERE id=?1", &[
                        DVal::t(row[0].s()), DVal::ot(p.get("model").and_then(Value::as_str)),
                        DVal::t(p.get("status").and_then(Value::as_str).unwrap_or("ready")),
                        DVal::ot(uri.as_deref()), DVal::t(capabilities.to_string()),
                        DVal::t(crate::printing::ipp::media_default(&capabilities)),
                        DVal::t(if capabilities["color_supported"].as_bool().unwrap_or(false) { "true" } else { "false" }),
                        DVal::t(if capabilities["duplex_supported"].as_bool().unwrap_or(false) { "true" } else { "false" }),
                        DVal::t(&stamp), DVal::ot(p.get("error").and_then(Value::as_str)),
                    ]).await;
                } else {
                let _ = x(&repo, "UPDATE printers SET model=?2, vendor_id=?3, product_id=?4, status=?5, detected_width_mm=?6, detected_length_mm=?7, detected_media_type=?8, detected_size_id=?9, last_seen=?10, last_error=?11, editor_lite_hint=(?12='true'), updated_at=?10 WHERE id=?1", &[
                    DVal::t(row[0].s()), DVal::ot(p.get("model").and_then(Value::as_str)), DVal::ot(p.get("vendor_id").and_then(Value::as_str)),
                    DVal::ot(p.get("product_id").and_then(Value::as_str)), DVal::t(p.get("status").and_then(Value::as_str).unwrap_or("ready")),
                    DVal::i(width as i64), DVal::i(length as i64), DVal::t(media), DVal::ot(detected), DVal::t(&stamp),
                    DVal::ot(p.get("error").and_then(Value::as_str)),
                    DVal::t(if p.get("editor_lite").and_then(Value::as_bool).unwrap_or(false) {"true"} else {"false"}),
                ]).await;
                }
            } else {
                // Discovery only stores a report cache row keyed as unadded? Keep discovered printers in a lightweight way:
                // auto-create is NOT done; admin must add. Store last report on scan completion only.
            }
            let _ = x(&repo, "UPDATE printer_scan_requests SET completed_at=?2 WHERE client_id=?1 AND completed_at IS NULL", &[DVal::t(&id), DVal::t(&stamp)]).await;
        }
        // Persist discovered devices for the add flow.
        let _ = DISCOVERED.lock().map(|mut map| { map.insert(id.clone(), body.clone()); });
    }
    if let Some(probes) = body.get("probes").and_then(Value::as_array) {
        for probe in probes {
            if let Some(probe_id) = probe.get("id").and_then(Value::as_str) {
                let _ = x(&repo, "UPDATE printer_probe_requests SET completed_at=?2, result_json=?3 WHERE id=?1", &[
                    DVal::t(probe_id), DVal::t(&stamp), DVal::t(probe.to_string()),
                ]).await;
            }
        }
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
        let office_print = query.get("office_print").map(|s| s == "1" || s == "true").unwrap_or(false);
        match jobs::claim_next_for(&repo, &id, office_print).await {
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
    let probes = q(&repo, "SELECT id, host FROM printer_probe_requests WHERE client_id=?1 AND completed_at IS NULL ORDER BY requested_at", &[DVal::t(&id)]).await.unwrap_or_default();
    Json(json!({
        "scan": !rows.is_empty() || !probes.is_empty(),
        "requests": rows.iter().map(|r| json!({"id": r[0].s(), "requested_at": r[1].s()})).collect::<Vec<_>>(),
        "probes": probes.iter().map(|r| json!({"id": r[0].s(), "host": r[1].s()})).collect::<Vec<_>>(),
    })).into_response()
}

use std::collections::HashMap;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interactive_data::{create_table, FieldInput, NewTable};
    use crate::models::{Layout, Widget, WidgetType};
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use ring::rand::SecureRandom;
    use tower::ServiceExt;

    fn pin_test_auth() {
        static PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        let path = PATH.get_or_init(|| {
            let path = std::env::temp_dir().join(format!("screentra-print-label-signing-{}.key", std::process::id()));
            if !path.exists() {
                let mut bytes = [0u8; 32];
                ring::rand::SystemRandom::new().fill(&mut bytes).unwrap();
                std::fs::write(&path, format!("{}\n", base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bytes))).unwrap();
            }
            path
        });
        std::env::set_var("SIGNAGE_SIGNING_KEY_FILE", path);
        std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
    }

    async fn session(repo: &ClientRepository, username: &str, role: &str) -> String {
        let auth = crate::auth::AuthState::from_env();
        let token = auth.issue_for(username, role);
        let now = chrono::Utc::now().to_rfc3339();
        x(repo, "INSERT INTO users (id, username, display_name, role, password_hash, active, created_at, updated_at) VALUES (?1, ?2, ?2, ?3, 'x', true, ?4, ?4)", &[
            DVal::t(username), DVal::t(username), DVal::t(role), DVal::t(&now),
        ]).await.unwrap();
        x(repo, "INSERT INTO sessions (token, username, expires_at, revoked) VALUES (?1, ?2, ?3, false)", &[
            DVal::t(&token), DVal::t(username), DVal::i(chrono::Utc::now().timestamp() + 3600),
        ]).await.unwrap();
        token
    }

    async fn http(app: &axum::Router, method: &str, uri: &str, token: Option<&str>, body: Option<&str>, capability: Option<&str>) -> (StatusCode, Value, String) {
        let mut req = Request::builder().method(method).uri(uri);
        if token.is_some() || body.is_some() || capability.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        if let Some(capability) = capability {
            req = req.header("X-SCREENTRA-PLAYER-CAPABILITY", capability);
        }
        let res = app.clone().oneshot(req.body(Body::from(body.unwrap_or("").to_string())).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value, text)
    }

    async fn http_bytes(app: &axum::Router, method: &str, uri: &str, token: Option<&str>, body: Option<&str>) -> (StatusCode, Vec<u8>) {
        let mut req = Request::builder().method(method).uri(uri).header("content-type", "application/json");
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let res = app.clone().oneshot(req.body(Body::from(body.unwrap_or("").to_string())).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 8 * 1024 * 1024).await.unwrap();
        (status, bytes.to_vec())
    }

    fn stamp() -> String { chrono::Utc::now().to_rfc3339() }

    fn pin_data_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("screentra-print-label-data-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("uploads")).unwrap();
        std::env::set_var("SIGNAGE_DATA_DIR", &dir);
        dir
    }

    fn interactive_layout(id: &str, widgets: Vec<Widget>) -> Layout {
        Layout {
            id: id.into(), name: "Print kiosk".into(), widgets, interactive: true,
            canvas_orientation: "landscape".into(), folder_id: None, page_type: "single".into(),
            timing_mode: "global".into(), duration: 15, shuffle: false, items: vec![],
            created_at: stamp(), updated_at: stamp(), data_capture: None, interactive_theme: None,
            kind: "interactive".into(), publish_at: None, expires_at: None,
        }
    }

    fn label_layout(id: &str) -> Layout {
        Layout {
            id: id.into(), name: "Visitor badge".into(),
            widgets: vec![Widget { id: format!("{id}-title"), widget_type: WidgetType::Text, x: 8.0, y: 10.0, w: 84.0, h: 18.0, z: 1, props: json!({"text":"VISITOR","font_size":22}) }],
            interactive: false, canvas_orientation: "portrait".into(), folder_id: None, page_type: "single".into(),
            timing_mode: "global".into(), duration: 15, shuffle: false, items: vec![],
            created_at: stamp(), updated_at: stamp(), data_capture: None, interactive_theme: None,
            kind: "label".into(), publish_at: None, expires_at: None,
        }
    }

    async fn seed_print_world(repo: &ClientRepository, layout_id: &str, widget_id: &str, copies: i64, table_id: &str, template_id: &str, record_id: &str) {
        store::ensure_ready(repo).await.unwrap();
        let (table, _) = create_table(repo, NewTable {
            name: "Visitors", description: None,
            fields: vec![FieldInput { label: Some("Name".into()), field_type: Some("text".into()), ..Default::default() }],
            source: "test", template_id: None, pii_level: None, slug: None, id: Some(table_id.into()), kind: "submissions", key_field: None,
        }, None).await.unwrap();
        x(repo, "INSERT INTO data_records (id, table_id, schema_version, values_json, collected_at, received_at, source, verified) VALUES (?1,?2,1,?3,?4,?4,'player',1)", &[
            DVal::t(record_id), DVal::t(&table.id), DVal::t(r#"{"name":"Ada"}"#), DVal::t(stamp()),
        ]).await.unwrap();
        repo.save_layout(&label_layout(template_id)).await.unwrap();
        x(repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES (?1,?2,'dk-1201',0,'fixed',true,'{}',?3,?3)", &[
            DVal::t(template_id), DVal::t(table_id), DVal::t(stamp()),
        ]).await.unwrap();
        let layout = interactive_layout(layout_id, vec![Widget {
            id: widget_id.into(), widget_type: WidgetType::Button, x: 10.0, y: 10.0, w: 20.0, h: 10.0, z: 1,
            props: json!({"label":"Print label","action":"print_label","print_template_id": template_id, "print_target":"same_client", "print_copies": copies}),
        }]);
        repo.save_layout(&layout).await.unwrap();
        repo.publish_layout_revision(&layout, Some("tester")).await.unwrap();
        x(repo, "INSERT INTO clients (id, name, address, last_seen, enrolled, assigned_layout_id) VALUES (?1,'Print kiosk','127.0.0.1',?2,true,?3)", &[
            DVal::t("kiosk-print"), DVal::t(stamp()), DVal::t(layout_id),
        ]).await.unwrap();
        x(repo, "INSERT INTO client_displays (client_id, display_index, connector, enabled, last_seen, assigned_layout_id) VALUES ('kiosk-print',0,'HDMI-A-1',true,?1,?2)", &[
            DVal::t(stamp()), DVal::t(layout_id),
        ]).await.unwrap();
        x(repo, "INSERT INTO printers (id, client_id, connection, vendor_id, product_id, model, serial, status, auto_cut, cut_every, enabled, created_at, updated_at) VALUES ('printer-kiosk','kiosk-print','usb','04f9','209d','QL-800','TESTSERIAL','ready',true,1,true,?1,?1)", &[
            DVal::t(stamp()),
        ]).await.unwrap();
    }

    #[tokio::test]
    async fn print_triggers_save_load_and_clamp_copies() {
        let _env = crate::PROCESS_ENV_TEST_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        store::ensure_ready(&repo).await.unwrap();
        repo.save_layout(&interactive_layout("layout-print-triggers", vec![])).await.unwrap();
        repo.save_layout(&label_layout("label-one")).await.unwrap();
        repo.save_layout(&label_layout("label-two")).await.unwrap();
        x(&repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES ('label-one',NULL,'dk-1201',0,'fixed',true,'{}',?1,?1)", &[DVal::t(stamp())]).await.unwrap();
        x(&repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES ('label-two',NULL,'dk-1201',0,'fixed',true,'{}',?1,?1)", &[DVal::t(stamp())]).await.unwrap();
        let token = session(&repo, "print-admin", "admin").await;
        let app = crate::api::router(state);
        let body = json!({"triggers":[
            {"template_id":"label-one","event":"submit","target":"same_client","copies":9,"enabled":true},
            {"template_id":"label-two","event":"submit","target":"same_client","copies":0,"enabled":true},
            {"template_id":"","event":"submit","target":"same_client","copies":1,"enabled":true}
        ]}).to_string();
        let (status, saved, text) = http(&app, "PUT", "/api/layouts/layout-print-triggers/print-triggers", Some(&token), Some(&body), None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let triggers = saved["triggers"].as_array().unwrap();
        assert_eq!(triggers.len(), 2, "{saved}");
        assert_eq!(triggers[0]["copies"], json!(5));
        assert_eq!(triggers[1]["copies"], json!(1));
        let (status, loaded, text) = http(&app, "GET", "/api/layouts/layout-print-triggers/print-triggers", Some(&token), None, None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(loaded["triggers"].as_array().unwrap().len(), 2);
        let viewer = session(&repo, "print-viewer", "viewer").await;
        let (status, _, _) = http(&app, "PUT", "/api/layouts/layout-print-triggers/print-triggers", Some(&viewer), Some(&body), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn after_submit_honors_every_enabled_trigger() {
        let _env = crate::PROCESS_ENV_TEST_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        let _data = pin_data_dir();
        let repo = crate::test_db::repo().await;
        store::ensure_ready(&repo).await.unwrap();
        repo.save_layout(&interactive_layout("layout-multi-print", vec![])).await.unwrap();
        repo.save_layout(&label_layout("label-a")).await.unwrap();
        repo.save_layout(&label_layout("label-b")).await.unwrap();
        x(&repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES ('label-a',NULL,'dk-1201',0,'fixed',true,'{}',?1,?1)", &[DVal::t(stamp())]).await.unwrap();
        x(&repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES ('label-b',NULL,'dk-1201',0,'fixed',true,'{}',?1,?1)", &[DVal::t(stamp())]).await.unwrap();
        x(&repo, "INSERT INTO clients (id, name, address, last_seen, enrolled) VALUES ('kiosk-multi','Multi','127.0.0.1',?1,true)", &[DVal::t(stamp())]).await.unwrap();
        x(&repo, "INSERT INTO printers (id, client_id, connection, vendor_id, product_id, model, serial, status, auto_cut, cut_every, enabled, created_at, updated_at) VALUES ('printer-multi','kiosk-multi','usb','04f9','209d','QL-800','MULTI','ready',true,1,true,?1,?1)", &[DVal::t(stamp())]).await.unwrap();
        x(&repo, "INSERT INTO print_triggers (id, layout_id, template_id, event, target, copies, enabled, created_at, updated_at) VALUES ('t1','layout-multi-print','label-a','submit','same_client',1,true,?1,?1)", &[DVal::t(stamp())]).await.unwrap();
        x(&repo, "INSERT INTO print_triggers (id, layout_id, template_id, event, target, copies, enabled, created_at, updated_at) VALUES ('t2','layout-multi-print','label-b','submit','same_client',2,true,?1,?1)", &[DVal::t(stamp())]).await.unwrap();
        x(&repo, "INSERT INTO print_triggers (id, layout_id, template_id, event, target, copies, enabled, created_at, updated_at) VALUES ('t3','layout-multi-print','label-a','submit','same_client',1,false,?1,?1)", &[DVal::t(stamp())]).await.unwrap();
        let probe = jobs::enqueue(&repo, jobs::Enqueue {
            template_id: "label-a".into(), table_id: None, record_id: None, trigger: "test".into(),
            reprint_of: None, copies: 1, requested_by: None, submitting_client: Some("kiosk-multi".into()),
            printer_id: None, sample: true,
        }).await;
        assert!(probe.is_ok(), "enqueue probe: {probe:?}");
        let result = jobs::after_submit(&repo, "layout-multi-print", "rec-1", "table-1", "kiosk-multi").await.expect("print");
        assert!(result["job_id"].as_str().is_some(), "{result}");
        assert_eq!(result["prints"].as_array().unwrap().len(), 2);
        let jobs = q(&repo, "SELECT COUNT(*) FROM print_jobs WHERE trigger='submit'", &[]).await.unwrap();
        assert_eq!(jobs[0][0].int(), Some(2));
    }

    #[tokio::test]
    async fn button_print_requires_kiosk_auth_record_and_clamps_copies() {
        let _env = crate::PROCESS_ENV_TEST_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        pin_test_auth();
        let _data = pin_data_dir();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        seed_print_world(&repo, "layout-btn-print", "btn-print", 99, "table-print", "label-print", "rec-print").await;
        let app = crate::api::router(state);
        let payload = json!({
            "client_id":"kiosk-print","display_index":0,"layout_id":"layout-btn-print","widget_id":"btn-print",
            "record_id":"rec-print","table_id":"table-print"
        }).to_string();
        let (status, _, text) = http(&app, "POST", "/api/data/print-label", None, Some(&payload), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");

        let auth = crate::auth::AuthState::from_env();
        let capability = auth.issue_player_capability("kiosk-print", 0);
        let missing = json!({
            "client_id":"kiosk-print","display_index":0,"layout_id":"layout-btn-print","widget_id":"btn-print"
        }).to_string();
        let (status, _, text) = http(&app, "POST", "/api/data/print-label", None, Some(&missing), Some(&capability)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("No record"), "{text}");

        let wrong = json!({
            "client_id":"kiosk-print","display_index":0,"layout_id":"layout-btn-print","widget_id":"btn-print",
            "record_id":"rec-print","table_id":"other-table"
        }).to_string();
        let (status, _, text) = http(&app, "POST", "/api/data/print-label", None, Some(&wrong), Some(&capability)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");

        let (status, job, text) = http(&app, "POST", "/api/data/print-label", None, Some(&payload), Some(&capability)).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(job["job_id"].as_str().is_some(), "{job}");
        assert!(job["token"].as_str().is_some(), "{job}");
        let copies = q(&repo, "SELECT copies, record_id, trigger FROM print_jobs WHERE id=?1", &[DVal::t(job["job_id"].as_str().unwrap())]).await.unwrap();
        assert_eq!(copies[0][0].int(), Some(5));
        assert_eq!(copies[0][1].s(), "rec-print");
        assert_eq!(copies[0][2].s(), "button");

        let (status, _, text) = http(&app, "POST", "/api/data/print-label", None, Some(&payload), Some(&capability)).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{text}");
    }

    #[tokio::test]
    async fn printers_api_returns_ql_kind_and_keeps_add_path() {
        let _env = crate::PROCESS_ENV_TEST_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        store::ensure_ready(&repo).await.unwrap();
        x(&repo, "INSERT INTO clients (id, name, address, last_seen, enrolled) VALUES ('kiosk-kind-api','Kind API','127.0.0.1',?1,true)", &[DVal::t(stamp())]).await.unwrap();
        x(&repo, "INSERT INTO printers (id, client_id, connection, vendor_id, product_id, model, serial, status, auto_cut, cut_every, enabled, created_at, updated_at) VALUES ('printer-kind-api','kiosk-kind-api','usb','04f9','209d','QL-800','LEGACYSERIAL','ready',true,1,true,?1,?1)", &[DVal::t(stamp())]).await.unwrap();
        let token = session(&repo, "print-kind-admin", "admin").await;
        let app = crate::api::router(state);

        let (status, listed, text) = http(&app, "GET", "/api/printers", Some(&token), None, None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let printers = listed["printers"].as_array().expect("printers");
        let legacy = printers.iter().find(|p| p["id"] == "printer-kind-api").expect("legacy printer");
        assert_eq!(legacy["kind"], json!("ql"), "{legacy}");
        assert_eq!(legacy["model"], json!("QL-800"));
        assert_eq!(legacy["connection"], json!("usb"));

        let (status, got, text) = http(&app, "GET", "/api/printers/printer-kind-api", Some(&token), None, None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(got["kind"], json!("ql"), "{got}");

        let add = json!({"client_id":"kiosk-kind-api","serial":"NEWSERIAL","model":"QL-800","vendor_id":"04f9","product_id":"209d"}).to_string();
        let (status, created, text) = http(&app, "POST", "/api/printers", Some(&token), Some(&add), None).await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        assert_eq!(created["kind"], json!("ql"), "{created}");
        assert_eq!(created["serial"], json!("NEWSERIAL"));
        assert_eq!(created["connection"], json!("usb"));
    }

    #[tokio::test]
    async fn standard_printer_add_by_ip_stores_capabilities_and_rejects_bad_hosts() {
        let _env = crate::PROCESS_ENV_TEST_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        store::ensure_ready(&repo).await.unwrap();
        x(&repo, "INSERT INTO clients (id, name, address, last_seen, enrolled) VALUES ('kiosk-office-api','Office API','127.0.0.1',?1,true)", &[DVal::t(stamp())]).await.unwrap();
        let token = session(&repo, "print-office-admin", "admin").await;
        let app = crate::api::router(state);

        let bad = json!({"client_id":"kiosk-office-api","host":"file:///tmp/printer"}).to_string();
        let (status, _, text) = http(&app, "POST", "/api/printers/probe", Some(&token), Some(&bad), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");

        let probe = json!({"client_id":"kiosk-office-api","host":"10.0.0.8"}).to_string();
        let (status, asked, text) = http(&app, "POST", "/api/printers/probe", Some(&token), Some(&probe), None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(asked["host"], json!("10.0.0.8"));

        let add = json!({
            "client_id":"kiosk-office-api",
            "serial":"office-uuid-1",
            "model":"Office Laser",
            "kind":"standard",
            "connection":"network",
            "uri":"ipp://10.0.0.8:631/ipp/print",
            "capabilities":{"color_supported":true,"duplex_supported":true,"media_supported":["na_letter_8.5x11in"],"media_ready":["iso_a4_210x297mm"],"document_formats":["application/pdf"]}
        }).to_string();
        let (status, created, text) = http(&app, "POST", "/api/printers", Some(&token), Some(&add), None).await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        assert_eq!(created["kind"], json!("standard"), "{created}");
        assert_eq!(created["connection"], json!("network"));
        assert_eq!(created["uri"], json!("ipp://10.0.0.8:631/ipp/print"));
        assert_eq!(created["color_supported"], json!(true));
        assert_eq!(created["duplex_supported"], json!(true));
        assert_eq!(created["default_media"], json!("a4"));
        assert_eq!(created["client_id"], json!("kiosk-office-api"));

        let smb = json!({"client_id":"kiosk-office-api","serial":"bad-uri","kind":"standard","uri":"smb://printer/lp"}).to_string();
        let (status, _, text) = http(&app, "POST", "/api/printers", Some(&token), Some(&smb), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    }

    #[tokio::test]
    async fn label_sizes_include_pages_and_sheets_and_keep_ql_width_cap() {
        let _env = crate::PROCESS_ENV_TEST_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        pin_test_auth();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        store::ensure_ready(&repo).await.unwrap();
        let token = session(&repo, "size-admin", "admin").await;
        let app = crate::api::router(state);

        let (status, listed, text) = http(&app, "GET", "/api/label-sizes", Some(&token), None, None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let sizes = listed["sizes"].as_array().expect("sizes");
        let dk = sizes.iter().find(|s| s["id"] == "dk-1201").expect("dk-1201");
        assert_eq!(dk["kind"], json!("die_cut"));
        assert_eq!(dk["printable_w"], json!(306));
        assert!(dk["page_size"].is_null());
        let letter = sizes.iter().find(|s| s["id"] == "page-letter").expect("letter");
        assert_eq!(letter["kind"], json!("page"));
        assert_eq!(letter["page_size"], json!("letter"));
        let sheet = sizes.iter().find(|s| s["id"] == "avery-5160").expect("5160");
        assert_eq!(sheet["kind"], json!("sheet"));
        assert_eq!(sheet["sheet_columns"], json!(3));
        assert_eq!(sheet["sheet_rows"], json!(10));
        assert!(sizes.iter().any(|s| s["id"] == "page-a4"));
        assert!(sizes.iter().any(|s| s["id"] == "avery-l7160"));

        let too_wide = json!({"name":"Too wide","kind":"die_cut","width_mm":102.0,"length_mm":51.0}).to_string();
        let (status, _, text) = http(&app, "POST", "/api/label-sizes", Some(&token), Some(&too_wide), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("62 mm"), "{text}");

        let page = json!({"name":"Custom letter","kind":"page","width_mm":215.9,"length_mm":279.4}).to_string();
        let (status, created, text) = http(&app, "POST", "/api/label-sizes", Some(&token), Some(&page), None).await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        assert_eq!(created["kind"], json!("page"));
        assert_eq!(created["color"], json!("color"));
    }

    #[tokio::test]
    async fn office_preview_returns_png_or_pdf_and_ql_preview_stays_png() {
        let _env = crate::PROCESS_ENV_TEST_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        pin_test_auth();
        let _data = pin_data_dir();
        let state = crate::test_db::runtime_state().await;
        let repo = state.client_repository();
        store::ensure_ready(&repo).await.unwrap();
        repo.save_layout(&label_layout("label-letter")).await.unwrap();
        repo.save_layout(&label_layout("label-ql")).await.unwrap();
        x(&repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES ('label-letter',NULL,'page-letter',0,'fixed',true,'{}',?1,?1)", &[DVal::t(stamp())]).await.unwrap();
        x(&repo, "INSERT INTO label_templates (layout_id, table_id, size_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at) VALUES ('label-ql',NULL,'dk-1201',0,'fixed',true,'{}',?1,?1)", &[DVal::t(stamp())]).await.unwrap();
        let token = session(&repo, "office-preview-admin", "admin").await;
        let app = crate::api::router(state);

        let (status, png) = http_bytes(&app, "POST", "/api/label-templates/label-letter/preview", Some(&token), Some(r#"{"sample":true}"#)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']), "office preview should be a PNG raster");

        let (status, pdf) = http_bytes(&app, "POST", "/api/label-templates/label-letter/preview", Some(&token), Some(r#"{"sample":true,"format":"pdf"}"#)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(pdf.starts_with(b"%PDF"), "office PDF preview");
        let pdf_text = String::from_utf8_lossy(&pdf);
        assert!(pdf_text.contains("/MediaBox [0 0 612.00 792.00]"), "{pdf_text}");

        let (status, ql) = http_bytes(&app, "POST", "/api/label-templates/label-ql/preview", Some(&token), Some(r#"{"sample":true}"#)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(ql.starts_with(&[0x89, b'P', b'N', b'G']), "QL preview stays PNG");
    }
}
