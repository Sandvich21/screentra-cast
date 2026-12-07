//! Test-form sandbox: the same checks and calculations as a real fill, sign or
//! layout submission, but nothing is stored, emailed or counted.

use super::*;
use crate::interactive_data::SubmitPayload;
use serde_json::Map;
use axum::extract::Path;

#[derive(Debug, Deserialize)]
pub struct TestPayload {
    #[serde(default)]
    template_id: Option<String>,
    /// "published", "draft", or "definition" (the definition field).
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    definition: Option<Definition>,
    #[serde(default)]
    values: Value,
    #[serde(default)]
    signature: Value,
    #[serde(default)]
    consent: bool,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    signer: Option<TestSigner>,
    /// Earlier steps of a multi-role test (data + roles from the last reply).
    #[serde(default)]
    previous: Option<Value>,
}

#[derive(Debug, Deserialize, Default)]
struct TestSigner {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    code: Option<String>,
}

struct Resolved {
    id: String,
    version: i64,
    def: Definition,
}

async fn resolve(repo: &ClientRepository, p: &TestPayload) -> Result<Resolved, Response> {
    if p.source.as_deref() == Some("definition") || (p.definition.is_some() && p.template_id.is_none()) {
        let def = p.definition.clone().ok_or_else(|| deny(StatusCode::BAD_REQUEST, "Send the form definition to test"))?;
        def.validate().map_err(|e| deny(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
        return Ok(Resolved { id: "definition".into(), version: 0, def });
    }
    let tid = p.template_id.as_deref().ok_or_else(|| deny(StatusCode::BAD_REQUEST, "Which form?"))?;
    let t = load_template(repo, tid).await.map_err(|e| e.into_response())?.ok_or_else(|| deny(StatusCode::NOT_FOUND, "Form not found"))?;
    let src = p.source.as_deref().unwrap_or("published");
    if src == "draft" {
        let rows = q(repo, "SELECT definition_json FROM esign_template_drafts WHERE template_id = ?1", &[DVal::t(&t.id)]).await.map_err(|e| OpError::Internal(e).into_response())?;
        let body = rows.first().and_then(|r| r[0].text()).ok_or_else(|| deny(StatusCode::NOT_FOUND, "This form has no saved draft"))?;
        let def: Definition = serde_json::from_str(&body).map_err(|e| OpError::Internal(e.to_string()).into_response())?;
        def.validate().map_err(|e| deny(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
        return Ok(Resolved { id: t.id, version: t.version, def });
    }
    Ok(Resolved { id: t.id, version: t.version, def: t.def })
}

fn counts_sql() -> &'static str {
    "SELECT
        (SELECT COUNT(*) FROM esign_documents),
        (SELECT COUNT(*) FROM esign_revisions),
        (SELECT COUNT(*) FROM esign_drafts),
        (SELECT COUNT(*) FROM esign_layout_entries),
        (SELECT COUNT(*) FROM esign_audit),
        (SELECT COUNT(*) FROM esign_workflow),
        (SELECT COUNT(*) FROM esign_links),
        (SELECT COUNT(*) FROM esign_pending_entries),
        (SELECT COUNT(*) FROM esign_mail_log),
        (SELECT COUNT(*) FROM esign_sessions),
        (SELECT COUNT(*) FROM esign_signers),
        (SELECT COALESCE(SUM(failed_attempts), 0) FROM esign_signers)"
}

/// Snapshot of every table a real fill would write, used by tests.
pub async fn record_counts(repo: &ClientRepository) -> Result<Vec<i64>, OpError> {
    let rows = q(repo, counts_sql(), &[]).await?;
    Ok(rows.first().map(|r| r.iter().map(|v| v.int().unwrap_or(0)).collect()).unwrap_or_default())
}

async fn bound_layouts(repo: &ClientRepository, template_id: &str) -> Result<Vec<Value>, OpError> {
    let rows = match q(repo, "SELECT b.layout_id, l.name, b.binding_json FROM layout_data_bindings b LEFT JOIN layouts l ON l.id = b.layout_id", &[]).await {
        Ok(r) => r,
        Err(_) => return Ok(vec![]),
    };
    let mut out = Vec::new();
    for r in rows {
        let b: Value = serde_json::from_str(&r[2].s()).unwrap_or(Value::Null);
        if b.pointer("/esign/template_id").and_then(Value::as_str) == Some(template_id) {
            out.push(json!({"id": r[0].s(), "name": r[1].text().unwrap_or_else(|| r[0].s()), "mode": b.pointer("/esign/mode"), "identity": b.pointer("/esign/identity"), "signature_required": b.pointer("/esign/signature_required")}));
        }
    }
    Ok(out)
}

/// Versions of the form the tester can pick, plus any bound layouts.
pub(super) async fn info_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Response {
    match info(&repo, &id).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn info(repo: &ClientRepository, id: &str) -> Result<Value, OpError> {
    ensure_templates(repo).await?;
    let t = load_template(repo, id).await?.ok_or_else(|| OpError::NotFound("Form not found".into()))?;
    let mut v = admin_template_json(repo, &t).await?;
    v["layouts"] = Value::Array(bound_layouts(repo, &t.id).await?);
    Ok(v)
}

pub(super) async fn compute_handler(State(repo): State<ClientRepository>, Json(p): Json<TestPayload>) -> Response {
    let r = match resolve(&repo, &p).await { Ok(r) => r, Err(e) => return e };
    let stage = stage_of(&r.def, p.role.as_deref());
    match template::compute(&r.def.for_stage(stage), &p.values) {
        Ok(c) => Json(json!({"ok": true, "data": c.data, "mismatches": c.mismatches, "test": true})).into_response(),
        Err(errors) => (StatusCode::OK, Json(json!({"ok": false, "errors": errors, "test": true}))).into_response(),
    }
}

fn stage_of(def: &Definition, role: Option<&str>) -> usize {
    let want = role.unwrap_or("");
    if want.is_empty() { return 0; }
    def.role_keys().iter().position(|k| k == want).unwrap_or(0)
}

fn test_signer(p: &TestPayload, role_label: &str) -> (String, String) {
    let s = p.signer.as_ref();
    let name = s.and_then(|x| x.name.as_deref()).map(str::trim).filter(|n| !n.is_empty())
        .map(|n| n.chars().take(80).collect())
        .unwrap_or_else(|| format!("Test signer ({role_label})"));
    let code = s.and_then(|x| x.code.as_deref()).map(str::trim).filter(|n| !n.is_empty())
        .map(|n| n.chars().take(20).collect())
        .unwrap_or_else(|| "TEST".to_string());
    (name, code)
}

pub(super) async fn sign_handler(State(repo): State<ClientRepository>, Json(p): Json<TestPayload>) -> Response {
    let r = match resolve(&repo, &p).await { Ok(r) => r, Err(e) => return e };
    if !p.consent { return deny(StatusCode::BAD_REQUEST, "Tick the consent box to sign electronically"); }
    let def = &r.def;
    let keys = def.role_keys();
    let stage_role = p.role.clone().unwrap_or_else(|| def.first_role());
    let stage = keys.iter().position(|k| *k == stage_role).ok_or(());
    let stage = match stage { Ok(i) => i, Err(()) => return deny(StatusCode::BAD_REQUEST, "Unknown signature step") };
    let prev_roles: Vec<Value> = p.previous.as_ref().and_then(|c| c.get("roles")).and_then(Value::as_array).cloned().unwrap_or_default();
    if def.multi_role() {
        // Must sign in order: every earlier step already signed, this one not yet.
        for (i, k) in keys.iter().enumerate() {
            let signed = prev_roles.get(i).and_then(|x| x.get("status")).and_then(Value::as_str) == Some("signed");
            if i < stage && !signed { return deny(StatusCode::CONFLICT, "The earlier signature steps must be signed first"); }
            if i == stage && signed { return deny(StatusCode::CONFLICT, "This step is already signed in this test"); }
        }
    }
    let submitted = if def.multi_role() {
        let prev_data = p.previous.as_ref().and_then(|c| c.get("data")).cloned().unwrap_or_else(|| json!({"fields": {}, "sections": {}}));
        def.merge_for_role(&prev_data, &p.values, &stage_role)
    } else { p.values.clone() };
    let computed = match template::compute(&def.for_stage(stage), &submitted) {
        Ok(c) => c,
        Err(errors) => return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": "Please check the highlighted fields", "errors": errors, "test": true}))).into_response(),
    };
    if !computed.mismatches.is_empty() {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": "The totals on the form do not match the server's calculation.", "mismatches": computed.mismatches, "test": true}))).into_response();
    }
    let (name, code) = test_signer(&p, &def.role_label(&stage_role));
    let signature = match clean_signature(&p.signature, &name) {
        Ok(s) => s,
        Err(e) => return deny(StatusCode::BAD_REQUEST, &e),
    };
    let now_utc = Utc::now();
    let signed_at_s = now_utc.to_rfc3339();
    let signed_at_display = display_time(&now_utc);
    let mut roles: Vec<Value> = if def.multi_role() {
        keys.iter().enumerate().map(|(i, k)| match prev_roles.get(i) {
            Some(r) if r.get("key").and_then(Value::as_str) == Some(k.as_str()) => r.clone(),
            _ => json!({"key": k, "label": def.role_label(k), "status": "waiting"}),
        }).collect()
    } else { vec![] };
    if def.multi_role() {
        roles[stage] = json!({
            "key": stage_role, "label": def.role_label(&stage_role), "status": "signed",
            "signer": {"id": "test", "code": code, "name": name, "external": false},
            "signature": signature, "identity_method": "test", "signed_at": signed_at_s, "revision": stage + 1
        });
    }
    let next_role = roles.iter().find(|r| r.get("status").and_then(Value::as_str) != Some("signed")).and_then(|r| r.get("key")).and_then(Value::as_str).map(str::to_string);
    let status = if next_role.is_some() { "in_progress" } else { "signed" };
    let title = format!("{} (test)", def.name);
    let blocks: Vec<render::RoleBlock> = if def.multi_role() { roles.iter().map(render::RoleBlock::from_state).collect() } else { vec![] };
    let bytes = render::render(&render::RenderInput {
        def, data: &computed.data, doc_id: "TEST", revision: (stage as i64) + 1, title: &title, template_version: r.version,
        signer_name: &name, signer_code: &code, signature: &signature,
        signed_at_display: &signed_at_display, pdf_date: &format!("D:{}Z", now_utc.format("%Y%m%d%H%M%S")),
        consent_text: &def.consent_text,
        audit: vec![
            render::AuditRow { label: "Test".into(), value: "This is a test. Nothing here was stored, emailed, sealed or counted.".into() },
            render::AuditRow { label: "Signed as".into(), value: format!("{name} ({code}), step {}", stage + 1).into() },
        ],
        events: vec![render::Event { at: signed_at_display.clone(), text: format!("Test signature for {}", def.role_label(&stage_role)) }],
        content_sha256: "-", key_fingerprint: "-", supersedes: None, preview: false, test: true,
        roles: blocks, signer_external: false,
    });
    let file = builder::store_preview_pdf(bytes);
    Json(json!({
        "test": true,
        "status": status,
        "next_role": next_role,
        "next_role_label": next_role.as_ref().map(|k| def.role_label(k)),
        "revision": (stage as i64) + 1,
        "title": title,
        "data": computed.data,
        "roles": roles,
        "signer": {"name": name, "code": code},
        "pdf_url": format!("/api/esign/preview/{file}"),
        "message": if next_role.is_some() { "Signed in this test. The next signature step is ready to try." } else { "Signed in this test. Nothing was stored or sealed." },
    })).into_response()
}

/// Read-only PIN check: never writes failed-attempt counters or the audit log.
async fn peek_identity(repo: &ClientRepository, code: &str, pin: &str) -> Result<SignerRow, Response> {
    let code = clean_code(code).map_err(|_| layout::field_errors("Enter your employee code", vec![layout::fe("$code", "Employee code", "Enter your employee code")]))?;
    let rows = q(repo, &format!("SELECT {SIGNER_COLS} FROM esign_signers WHERE code = ?1"), &[DVal::t(&code)]).await.map_err(|e| OpError::Internal(e).into_response())?;
    let signer = rows.first().map(|r| signer_from(r)).filter(|s| s.active && !s.external);
    let generic = "Employee code or PIN is not right";
    let Some(signer) = signer else {
        let _ = crate::auth::verify_password(pin, dummy_hash());
        return Err(layout::field_errors(generic, vec![layout::fe("$code", "Employee code", generic)]));
    };
    if let Some(until) = signer.locked_until.as_deref().and_then(parse_time) {
        if until > Utc::now() {
            return Err(deny(StatusCode::TOO_MANY_REQUESTS, "This person is locked out. The test does not change that."));
        }
    }
    let ok = signer.pin_hash.as_deref().map(|h| crate::auth::verify_password(pin, h)).unwrap_or_else(|| { let _ = crate::auth::verify_password(pin, dummy_hash()); false });
    if !ok {
        return Err(layout::field_errors(generic, vec![layout::fe("$pin", "PIN", generic)]));
    }
    Ok(signer)
}

pub(super) async fn layout_handler(State(repo): State<ClientRepository>, Json(p): Json<SubmitPayload>) -> Response {
    match layout_test(&repo, &p).await {
        Ok(v) => Json(v).into_response(),
        Err(r) => r,
    }
}

async fn layout_test(repo: &ClientRepository, p: &SubmitPayload) -> Result<Value, Response> {
    let mut layout = repo.get_layout(&p.layout_id).await.map_err(|e| OpError::Internal(e).into_response())?.ok_or_else(|| deny(StatusCode::NOT_FOUND, "Layout not found"))?;
    crate::interactive_data::attach_data_capture(repo, &mut layout).await.map_err(|e| e.into_response())?;
    let capture = layout.data_capture.clone().ok_or_else(|| deny(StatusCode::CONFLICT, "This layout is not bound to an e-sign form"))?;
    if capture.get("kind").and_then(Value::as_str) != Some("esign") {
        return Err(deny(StatusCode::CONFLICT, "This layout is not bound to an e-sign form"));
    }
    let b: layout::EsignBinding = serde_json::from_value(capture.get("esign").cloned().unwrap_or(Value::Null)).map_err(|_| deny(StatusCode::CONFLICT, "This layout's form binding is damaged"))?;
    let t = load_template(repo, &b.template_id).await.map_err(|e| e.into_response())?.filter(|t| !t.archived).ok_or_else(|| deny(StatusCode::CONFLICT, "The form for this layout is not available any more"))?;
    let pinned = capture.get("schema_version").and_then(Value::as_i64).unwrap_or(t.version);
    let def = if pinned == t.version { t.def.clone() } else { template_version(repo, &t.id, pinned).await.map_err(|e| e.into_response())?.unwrap_or_else(|| t.def.clone()) };
    let section = b.section.as_deref().and_then(|k| def.section(k)).cloned();

    let mut fields = Map::new();
    let mut row = Map::new();
    let (mut code, mut pin) = (None::<String>, None::<String>);
    let (mut ext_name, mut ext_email) = (None::<String>, None::<String>);
    let mut sent: Vec<String> = capture.get("fields").and_then(Value::as_array).map(|f| f.iter().filter_map(|x| x["key"].as_str().map(str::to_string)).collect()).unwrap_or_default();
    for (k, v) in &p.values {
        if k == "$code" { code = v.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()); sent.push(k.clone()); continue; }
        if k == "$pin" { pin = v.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()); sent.push(k.clone()); continue; }
        if k == "$name" { ext_name = v.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()); sent.push(k.clone()); continue; }
        if k == "$email" { ext_email = v.as_str().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()); sent.push(k.clone()); continue; }
        if let Some(f) = k.strip_prefix("f.") {
            if def.fields.iter().any(|d| d.key == f && d.field_type != "calc" && d.field_type != "signature") { fields.insert(f.to_string(), v.clone()); sent.push(k.clone()); }
        } else if let (Some(c), Some(s)) = (k.strip_prefix("r."), section.as_ref()) {
            if s.columns.iter().any(|d| d.key == c && d.field_type != "calc") { row.insert(c.to_string(), v.clone()); sent.push(k.clone()); }
        }
    }
    let row_has_values = row.values().any(|v| !layout::blank(v));
    let collected = p.collected_at.as_deref().filter(|s| s.len() <= 64).and_then(parse_time).map(|t| t.min(Utc::now() + chrono::Duration::minutes(5))).unwrap_or_else(Utc::now);

    let (signer_name, signer_code, method): (String, String, String) = if b.identity == "external" {
        let mut errors = Vec::new();
        if ext_name.as_deref().map(str::trim).filter(|n| !n.is_empty()).is_none() { errors.push(layout::fe("$name", "Your name", "Enter your name")); }
        let email = ext_email.clone().filter(|m| mail::valid_email(m));
        if email.is_none() { errors.push(layout::fe("$email", "Your email", "Enter a valid email address")); }
        if !errors.is_empty() { return Err(layout::field_errors("Enter your name and a valid email address", errors)); }
        (ext_name.unwrap(), email.unwrap(), "test-external".into())
    } else if b.identity == "anonymous" {
        ("Anyone".into(), "ANON".into(), "anonymous".into())
    } else {
        let s = peek_identity(repo, &code.clone().unwrap_or_default(), &pin.clone().unwrap_or_default()).await?;
        if !s.may_sign_def(&def) {
            return Err(layout::field_errors("You are not on the list of people who fill in this form", vec![layout::fe("_form", "Identity", "You are not on the list of people who fill in this form")]));
        }
        (s.name, s.code, "layout:code+pin".into())
    };

    let day = collected.with_timezone(&Local).date_naive();
    let bounds = b.period_bounds(day);
    let anchor = bounds.map(|(start, end)| if b.period_anchor == "end" { end } else { start });
    if let (Some(pe), Some(pk)) = (anchor, def.summary.period.as_deref()) {
        if def.fields.iter().any(|f| f.key == pk && f.field_type == "date") && fields.get(pk).map(layout::blank).unwrap_or(true) {
            fields.insert(pk.to_string(), json!(pe.to_string()));
        }
    }
    if row_has_values {
        if let Some(s) = &section {
            for c in s.columns.iter().filter(|c| c.field_type == "date") {
                if row.get(&c.key).map(layout::blank).unwrap_or(true) { row.insert(c.key.clone(), json!(day.to_string())); }
            }
        }
    }

    let mut input = json!({"fields": Value::Object(fields.clone()), "sections": {}});
    if let (true, Some(s)) = (row_has_values, &section) { input["sections"][&s.key] = json!([Value::Object(row.clone())]); }
    let row_index = if row_has_values { Some(0usize) } else { None };
    let computed = match template::compute(&def, &input) {
        Ok(c) => c,
        Err(e) => return Err(layout::field_errors("Please check the highlighted fields", layout::map_errors(e, section.as_ref().map(|s| s.key.as_str()), row_index, &sent))),
    };

    if b.identity == "external" {
        // A real submit would email a confirmation and keep the entry pending.
        return Ok(json!({
            "test": true, "status": "pending_confirmation", "pending_confirmation": true,
            "message": "In a real submission this would stay pending until the person opened a link emailed to them. Nothing was stored or emailed.",
            "data": computed.data, "signer": {"name": signer_name, "email": signer_code},
        }));
    }

    if b.mode == "append_row" {
        return Ok(json!({
            "test": true, "status": "draft",
            "message": "In a real submission this would add a row to the person's open form (a draft). Nothing was stored.",
            "data": computed.data, "signer": {"name": signer_name, "code": signer_code}, "identity_method": method,
        }));
    }

    // Entry mode.
    if b.signature_required {
        return Ok(json!({
            "test": true, "status": "draft", "signature_required": true,
            "message": "In a real submission this would become a draft waiting for a signature. Nothing was stored.",
            "data": computed.data, "values": input, "signer": {"name": signer_name, "code": signer_code}, "identity_method": method,
        }));
    }

    let now_utc = Utc::now();
    let title = format!("{} (test)", def.name);
    let signed_at_display = display_time(&now_utc);
    let bytes = render::render(&render::RenderInput {
        def: &def, data: &computed.data, doc_id: "TEST", revision: 1, title: &title, template_version: pinned,
        signer_name: &signer_name, signer_code: &signer_code, signature: &json!({"type": "none", "identity": "test"}),
        signed_at_display: &signed_at_display, pdf_date: &format!("D:{}Z", now_utc.format("%Y%m%d%H%M%S")),
        consent_text: &def.consent_text,
        audit: vec![render::AuditRow { label: "Test".into(), value: "This is a test. Nothing here was stored, emailed, sealed or counted.".into() }],
        events: vec![], content_sha256: "-", key_fingerprint: "-", supersedes: None, preview: false, test: true,
        roles: vec![], signer_external: b.identity == "external",
    });
    let file = builder::store_preview_pdf(bytes);
    Ok(json!({
        "test": true, "status": "saved", "sealed": true, "signed": false,
        "message": "In a real submission this would be sealed now. Nothing was stored.",
        "data": computed.data, "pdf_url": format!("/api/esign/preview/{file}"),
        "signer": {"name": signer_name, "code": signer_code}, "identity_method": method, "title": title,
    }))
}
