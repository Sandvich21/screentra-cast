//! Server side of the visual form builder: PDF previews of an unsaved
//! definition, duplicating a form as a starting point, and version history.
//! Saving goes through the existing create/update template routes, which
//! validate the definition and add a template version for every change.

use super::*;

const PREVIEW_TTL_SECONDS: u64 = 600;
const MAX_PREVIEWS: usize = 32;

struct Preview { bytes: Vec<u8>, at: std::time::Instant }

fn previews() -> &'static Mutex<HashMap<String, Preview>> {
    static P: OnceLock<Mutex<HashMap<String, Preview>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Deserialize)]
pub(super) struct PreviewPayload {
    definition: Definition,
    #[serde(default)]
    values: Value,
}

/// Render an unsaved definition with the builder's sample values. The PDF is
/// kept in memory for ten minutes under a random name, so the builder can
/// show it in an iframe (which cannot carry the admin token).

/// Keep a PDF in memory under a random name for ten minutes (iframe-safe URL).
pub(super) fn store_preview_pdf(bytes: Vec<u8>) -> String {
    let name = format!("{}.pdf", random_token());
    {
        let mut map = previews().lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, v| v.at.elapsed().as_secs() < PREVIEW_TTL_SECONDS);
        while map.len() >= MAX_PREVIEWS {
            let oldest = map.iter().min_by_key(|(_, v)| v.at).map(|(k, _)| k.clone());
            match oldest { Some(k) => { map.remove(&k); } None => break }
        }
        map.insert(name.clone(), Preview { bytes, at: std::time::Instant::now() });
    }
    name
}

pub(super) async fn preview_handler(Json(p): Json<PreviewPayload>) -> Response {
    if let Err(e) = p.definition.validate() {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": e}))).into_response();
    }
    let def = &p.definition;
    // Like a draft: show what is filled in, flag nothing as missing.
    let data = match template::compute_draft(def, &p.values) {
        Ok(c) => c.data,
        Err(_) => match template::compute_draft(def, &json!({})) {
            Ok(c) => c.data,
            Err(errors) => return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": "The formulas cannot be calculated", "errors": errors}))).into_response(),
        },
    };
    let now_utc = Utc::now();
    let title = format!("{} (preview)", def.name);
    let bytes = render::render_off_async(&render::RenderInput {
        def, data: &data, doc_id: "preview", revision: 1, title: &title, template_version: 0,
        signer_name: "Sample Signer", signer_code: "E000", signature: &json!({}),
        signed_at_display: &display_time(&now_utc), pdf_date: &format!("D:{}Z", now_utc.format("%Y%m%d%H%M%S")),
        consent_text: &def.consent_text,
        audit: vec![render::AuditRow { label: "Preview".into(), value: "Not a signed document. Nothing on this page is sealed.".into() }],
        events: vec![], content_sha256: "-", key_fingerprint: "-", supersedes: None, preview: true, test: false,
        roles: if def.multi_role() { def.role_keys().iter().map(|k| render::RoleBlock { label: def.role_label(k), name: String::new(), code: String::new(), signature: Value::Null, signed_at: String::new(), signed: false, external: false }).collect() } else { vec![] },
        signer_external: false,
    });
    let name = store_preview_pdf(bytes);
    Json(json!({"url": format!("/api/esign/preview/{name}"), "expires_in": PREVIEW_TTL_SECONDS})).into_response()
}

pub(super) async fn preview_pdf_handler(Path(file): Path<String>) -> Response {
    let map = previews().lock().unwrap_or_else(|e| e.into_inner());
    match map.get(&file).filter(|v| v.at.elapsed().as_secs() < PREVIEW_TTL_SECONDS) {
        Some(p) => (
            [
                (header::CONTENT_TYPE, "application/pdf"),
                (header::CONTENT_DISPOSITION, "inline; filename=\"form-preview.pdf\""),
                (header::CACHE_CONTROL, "no-store"),
            ],
            p.bytes.clone(),
        ).into_response(),
        None => deny(StatusCode::NOT_FOUND, "Preview expired; refresh it in the builder"),
    }
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct DuplicatePayload { #[serde(default)] name: Option<String> }

/// Copy a form (built-in or not) into a new, editable form at version 1.
pub(super) async fn duplicate_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Path(id): Path<String>, body: Bytes) -> Result<Json<Value>, OpError> {
    ensure_templates(&repo).await?;
    let t = load_template(&repo, &id).await?.ok_or_else(|| OpError::NotFound("Form not found".into()))?;
    let mut def = t.def.clone();
    let opts: DuplicatePayload = if body.is_empty() { DuplicatePayload::default() } else { serde_json::from_slice(&body).map_err(|_| OpError::Invalid("Bad request body".into()))? };
    let name = opts.name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| format!("{} (copy)", def.name));
    def.name = clean_text(&name, 120, "Form name")?;
    def.validate().map_err(OpError::Invalid)?;
    let base = crate::interactive_data::sanitize_key(&def.name).replace('_', "-");
    let base: String = base.chars().take(50).collect();
    let mut slug = if base.is_empty() { "form".to_string() } else { base };
    let mut n = 2;
    while load_template(&repo, &slug).await?.is_some() {
        let stem: String = slug.trim_end_matches(|c: char| c.is_ascii_digit() || c == '-').chars().take(50).collect();
        slug = format!("{stem}-{n}");
        n += 1;
        if n > 200 { return Err(OpError::Conflict("Too many copies".into())); }
    }
    let new_id = Uuid::new_v4().to_string();
    let body = serde_json::to_string(&def).map_err(|e| OpError::Internal(e.to_string()))?;
    let ts = now();
    tx(&repo, &[
        st("INSERT INTO esign_templates (id, slug, kind, name, version, definition_json, builtin, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 1, ?5, 0, ?6, ?6)", vec![DVal::t(&new_id), DVal::t(&slug), DVal::t(&def.kind), DVal::t(&def.name), DVal::t(&body), DVal::t(&ts)]),
        st("INSERT INTO esign_template_versions (template_id, version, definition_json, created_at, created_by) VALUES (?1, 1, ?2, ?3, ?4)", vec![DVal::t(&new_id), DVal::t(&body), DVal::t(&ts), DVal::t(&principal.username)]),
        audit_stmt(&principal.username, "template_duplicated", None, None, None, None, &json!({"from": t.slug, "from_version": t.version, "template": slug})),
    ]).await.map_err(|e| tx_err(e, "Form"))?;
    Ok(Json(template_json(&load_template(&repo, &new_id).await?.ok_or_else(|| OpError::Internal("template vanished".into()))?)))
}

pub(super) async fn versions_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Result<Json<Value>, OpError> {
    let t = load_template(&repo, &id).await?.ok_or_else(|| OpError::NotFound("Form not found".into()))?;
    let rows = q(&repo, "SELECT version, created_at, created_by FROM esign_template_versions WHERE template_id = ?1 ORDER BY version DESC LIMIT 200", &[DVal::t(&t.id)]).await?;
    let used = q(&repo, "SELECT template_version, COUNT(*) FROM esign_revisions r JOIN esign_documents d ON d.id = r.document_id WHERE d.template_id = ?1 GROUP BY template_version", &[DVal::t(&t.id)]).await?;
    let count = |v: i64| used.iter().find(|u| u[0].int() == Some(v)).and_then(|u| u[1].int()).unwrap_or(0);
    Ok(Json(json!({"versions": rows.iter().map(|r| { let v = r[0].int().unwrap_or(0); json!({"version": v, "created_at": r[1].s(), "created_by": r[2].text(), "signed_revisions": count(v)}) }).collect::<Vec<_>>()})))
}
