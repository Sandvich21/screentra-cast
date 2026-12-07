//! Phase 2: the staff portal (`/esign/`), emailed single-use links, the
//! multi-role signing workflow's notifications, and entries from people
//! outside the organization (confirmed by email before they count).
//!
//! * Staff sign in on their own device with Google (identity = the verified
//!   Google email, matched to a person in E-Signatures > People) or with
//!   employee code + PIN. The session is an HttpOnly cookie; every POST also
//!   needs the `X-Esign-Portal: 1` header (a cross-site form cannot set it).
//!   People only ever see their own drafts and documents, documents waiting
//!   for their signature, and forms they may fill.
//! * Links (`/esign/#link=<token>`) are random 256-bit tokens stored hashed,
//!   with an expiry and a use count. A "sign" link lets the addressee sign one
//!   document as one role; a "confirm" link turns a pending outsider entry into
//!   a draft (then lets them sign it) or seals it.
//! * Displays never receive entries back: a layout submit answers with ids and
//!   a status only, and nothing here is reachable with a player credential.

use super::layout::{self, DraftQuery, EsignBinding};
use super::mail::{self, Message};
use super::*;
use axum::response::Redirect;
use serde::Serialize;
use serde_json::Map;

pub const PORTAL_COOKIE: &str = "esign_portal";
const PORTAL_ORIGIN: &str = "portal";
const PORTAL_IDLE_SECONDS: i64 = 1800;
const PORTAL_MAX_SECONDS: i64 = 12 * 3600;
const SIGN_LINK_HOURS: i64 = 168;
const CONFIRM_LINK_HOURS: i64 = 48;
const MAX_NOTIFY: usize = 10;
pub const GOOGLE_PORTAL_CALLBACK: &str = "/api/esign/portal/google/callback";

fn yes() -> bool { true }
fn d_display_hour() -> i64 { 10 }
fn d_email_hour() -> i64 { 3 }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PortalSettings {
    /// Staff may sign in to the portal with employee code + PIN.
    #[serde(default = "yes")]
    pub pin: bool,
    /// Staff may sign in with Google (needs the server's Google client).
    #[serde(default = "yes")]
    pub google: bool,
    /// A Google sign-in from these domains with no matching person creates one.
    #[serde(default)]
    pub auto_create_domains: Vec<String>,
    /// Address used in emailed links, e.g. https://signage.example.com. Empty: SIGNAGE_PUBLIC_URL.
    #[serde(default)]
    pub base_url: String,
    #[serde(default = "d_display_hour")]
    pub external_per_display_hour: i64,
    #[serde(default = "d_email_hour")]
    pub external_per_email_hour: i64,
    /// Email the next signer when a multi-role form moves on.
    #[serde(default = "yes")]
    pub notify_next: bool,
}

impl Default for PortalSettings {
    fn default() -> Self { serde_json::from_value(json!({})).expect("defaults") }
}

impl PortalSettings {
    fn clean(mut self) -> Result<Self, String> {
        self.auto_create_domains = self.auto_create_domains.iter().map(|d| d.trim().trim_start_matches('@').to_ascii_lowercase()).filter(|d| !d.is_empty()).collect();
        if self.auto_create_domains.len() > 10 || self.auto_create_domains.iter().any(|d| d.len() > 253 || !d.contains('.') || !d.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')) {
            return Err("Domains look like example.com (up to 10)".into());
        }
        self.base_url = self.base_url.trim().trim_end_matches('/').to_string();
        if !self.base_url.is_empty() {
            let u = url::Url::parse(&self.base_url).map_err(|_| "The portal address must be a full URL like https://signage.example.com".to_string())?;
            if !matches!(u.scheme(), "https" | "http") || u.host_str().is_none() || u.path() != "/" || u.query().is_some() {
                return Err("The portal address must be a full URL like https://signage.example.com (no path)".into());
            }
        }
        self.external_per_display_hour = self.external_per_display_hour.clamp(1, 500);
        self.external_per_email_hour = self.external_per_email_hour.clamp(1, 50);
        Ok(self)
    }
}

pub async fn portal_settings(repo: &ClientRepository) -> Result<PortalSettings, OpError> {
    Ok(mail::get_setting(repo, "portal").await?.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default())
}

fn base_url(s: &PortalSettings, headers: Option<&HeaderMap>) -> Option<String> {
    if !s.base_url.is_empty() { return Some(s.base_url.clone()); }
    if let Ok(v) = std::env::var("SIGNAGE_PUBLIC_URL") {
        let v = v.trim().trim_end_matches('/');
        if !v.is_empty() { return Some(v.to_string()); }
    }
    // An admin pressing "Send": the address their browser uses.
    let origin = headers?.get(header::ORIGIN)?.to_str().ok()?;
    let u = url::Url::parse(origin).ok()?;
    matches!(u.scheme(), "https" | "http").then(|| origin.trim_end_matches('/').to_string())
}

fn google_available(s: &PortalSettings) -> bool { s.google && crate::oidc::missing_config().is_none() }

// ── Portal sessions ─────────────────────────────────────────────────────────

fn secure(headers: &HeaderMap) -> bool { crate::auth::request_is_https(headers) }

fn session_cookie(token: &str, secure: bool) -> String {
    format!("{PORTAL_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={PORTAL_MAX_SECONDS}{}", if secure { "; Secure" } else { "" })
}
fn clear_cookie(secure: bool) -> String {
    format!("{PORTAL_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{}", if secure { "; Secure" } else { "" })
}

fn with_cookie(mut r: Response, cookie: &str) -> Response {
    if let Ok(v) = header::HeaderValue::from_str(cookie) { r.headers_mut().append(header::SET_COOKIE, v); }
    r
}

/// POSTs must carry `X-Esign-Portal: 1`; browsers do not let another site set it.
fn csrf_ok(headers: &HeaderMap) -> bool { headers.get("x-esign-portal").and_then(|v| v.to_str().ok()) == Some("1") }

fn csrf_deny() -> Response { deny(StatusCode::FORBIDDEN, "Missing request header; reload the page") }

async fn start_session(repo: &ClientRepository, signer: &SignerRow, method: &str, ip: &str) -> Result<String, Response> {
    let token = random_token();
    let ts = now();
    tx(repo, &[
        st("INSERT INTO esign_sessions (token_hash, signer_id, origin, method, created_at, last_seen_at, idle_seconds) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
            vec![DVal::t(token_hash(&token)), DVal::t(&signer.id), DVal::t(PORTAL_ORIGIN), DVal::t(method), DVal::t(&ts), DVal::i(PORTAL_IDLE_SECONDS)]),
        audit_stmt(PORTAL_ORIGIN, "identified", None, Some(&signer.id), Some(PORTAL_ORIGIN), Some(ip), &json!({"method": method})),
    ]).await.map_err(|e| tx_err(e, "Session").into_response())?;
    Ok(token)
}

pub struct PortalUser { pub signer: SignerRow, pub method: String }

pub async fn portal_session(repo: &ClientRepository, headers: &HeaderMap) -> Result<PortalUser, Response> {
    let token = crate::oidc::cookie_value(headers, PORTAL_COOKIE).unwrap_or_default();
    if token.is_empty() || token.len() > 100 { return Err(deny(StatusCode::UNAUTHORIZED, "Sign in first")); }
    let h = token_hash(&token);
    let rows = q(repo, "SELECT signer_id, created_at, last_seen_at, idle_seconds, method FROM esign_sessions WHERE token_hash = ?1 AND origin = ?2 AND ended_at IS NULL", &[DVal::t(&h), DVal::t(PORTAL_ORIGIN)]).await.map_err(|e| OpError::Internal(e).into_response())?;
    let Some(r) = rows.first() else { return Err(deny(StatusCode::UNAUTHORIZED, "Signed out. Sign in again.")) };
    let created = parse_time(&r[1].s()).unwrap_or_else(Utc::now);
    let last = parse_time(&r[2].s()).unwrap_or_else(Utc::now);
    let idle = r[3].int().unwrap_or(PORTAL_IDLE_SECONDS);
    if Utc::now() > last + chrono::Duration::seconds(idle) || Utc::now() > created + chrono::Duration::seconds(PORTAL_MAX_SECONDS) {
        let _ = x(repo, "UPDATE esign_sessions SET ended_at = ?1 WHERE token_hash = ?2", &[DVal::t(now()), DVal::t(&h)]).await;
        return Err(deny(StatusCode::UNAUTHORIZED, "Signed out after inactivity. Sign in again."));
    }
    let signer = load_signer(repo, &r[0].s()).await.map_err(|e| e.into_response())?.filter(|s| s.active && !s.external).ok_or_else(|| deny(StatusCode::UNAUTHORIZED, "Your access was turned off"))?;
    let _ = x(repo, "UPDATE esign_sessions SET last_seen_at = ?1 WHERE token_hash = ?2", &[DVal::t(now()), DVal::t(&h)]).await;
    Ok(PortalUser { signer, method: r[4].s() })
}

fn me_json(u: &PortalUser) -> Value {
    json!({"id": u.signer.id, "name": u.signer.name, "code": u.signer.code, "email": u.signer.email, "method": u.method, "groups": u.signer.groups})
}

// ── Sign-in ─────────────────────────────────────────────────────────────────

pub(super) async fn config_handler(State(repo): State<ClientRepository>, headers: HeaderMap) -> Response {
    let s = match portal_settings(&repo).await { Ok(s) => s, Err(e) => return e.into_response() };
    let me = portal_session(&repo, &headers).await.ok().map(|u| me_json(&u));
    Json(json!({"google": google_available(&s), "pin": s.pin, "signed_in": me.is_some(), "me": me, "idle_seconds": PORTAL_IDLE_SECONDS})).into_response()
}

pub(super) async fn pin_handler(State(repo): State<ClientRepository>, conn: Conn, headers: HeaderMap, Json(p): Json<IdentifyPayload>) -> Response {
    if !csrf_ok(&headers) { return csrf_deny(); }
    let s = match portal_settings(&repo).await { Ok(s) => s, Err(e) => return e.into_response() };
    if !s.pin { return deny(StatusCode::FORBIDDEN, "Sign in with Google"); }
    let ip = client_ip(&headers, conn_ref(&conn));
    if !identify_allowed(&format!("portal-ip:{ip}")) { return deny(StatusCode::TOO_MANY_REQUESTS, "Too many attempts; wait a minute"); }
    let code = p.code.clone().unwrap_or_default();
    let signer = match verify_identity(&repo, &Identifier::Code(code), &p.pin, PORTAL_ORIGIN, &ip).await { Ok(s) => s, Err((c, m)) => return deny(c, &m) };
    let method = "portal:code+pin";
    match start_session(&repo, &signer, method, &ip).await {
        Ok(token) => with_cookie(Json(json!({"signed_in": true, "me": me_json(&PortalUser { signer, method: method.into() })})).into_response(), &session_cookie(&token, secure(&headers))),
        Err(r) => r,
    }
}

pub(super) async fn google_start_handler(State(repo): State<ClientRepository>, headers: HeaderMap) -> Response {
    let s = match portal_settings(&repo).await { Ok(s) => s, Err(e) => return e.into_response() };
    if !s.google { return deny(StatusCode::FORBIDDEN, "Google sign-in is turned off for e-signatures"); }
    let cfg = match crate::oidc::Config::from_env() { Ok(c) => c, Err(m) => return deny(StatusCode::SERVICE_UNAVAILABLE, &m) };
    let started = crate::oidc::begin(&cfg, "esign-portal", json!({}), GOOGLE_PORTAL_CALLBACK, None);
    with_cookie(Json(json!({"url": started.url})).into_response(), &crate::oidc::binding_cookie(&started.binding, secure(&headers) || cfg.public_base.starts_with("https://")))
}

#[derive(Deserialize)]
pub(super) struct CallbackQuery { #[serde(default)] code: Option<String>, #[serde(default)] state: Option<String>, #[serde(default)] error: Option<String> }

fn portal_redirect(err: Option<&str>) -> Response {
    match err {
        None => Redirect::to("/esign/").into_response(),
        Some(m) => Redirect::to(&format!("/esign/?error={}", url::form_urlencoded::byte_serialize(m.as_bytes()).collect::<String>())).into_response(),
    }
}

/// Match a verified Google email to a person; optionally create one for an allowed domain.
pub(super) async fn signer_for_google(repo: &ClientRepository, s: &PortalSettings, email: &str, name: Option<&str>) -> Result<SignerRow, String> {
    let rows = q(repo, &format!("SELECT {SIGNER_COLS} FROM esign_signers WHERE LOWER(email) = ?1 AND (kind IS NULL OR kind <> 'external')"), &[DVal::t(email)]).await.map_err(|e| e.to_string())?;
    let found: Vec<SignerRow> = rows.iter().map(|r| signer_from(r)).collect();
    match found.len() {
        1 if found[0].active => return Ok(found[0].clone()),
        1 => return Err("Your e-signature access is turned off. Ask an administrator.".into()),
        0 => {}
        _ => return Err(format!("More than one person has the email {email}. Ask an administrator to fix it in E-Signatures > People.")),
    }
    let domain = email.rsplit_once('@').map(|(_, d)| d).unwrap_or("");
    if !s.auto_create_domains.iter().any(|d| d == domain) {
        return Err(format!("No one in E-Signatures > People has the email {email}. Ask an administrator to add it to your person."));
    }
    let id = Uuid::new_v4().to_string();
    let code = format!("G-{}", &random_token().replace(['-', '_'], "").to_ascii_uppercase()[..8]);
    let display = name.map(str::trim).filter(|n| !n.is_empty()).map(|n| n.chars().take(80).collect::<String>()).unwrap_or_else(|| email.split('@').next().unwrap_or(email).to_string());
    let ts = now();
    tx(repo, &[
        st("INSERT INTO esign_signers (id, code, display_name, email, pin_hash, card_hash, active, failed_attempts, locked_until, created_at, updated_at, groups_json, kind) VALUES (?1, ?2, ?3, ?4, NULL, NULL, 1, 0, NULL, ?5, ?5, NULL, 'staff')",
            vec![DVal::t(&id), DVal::t(&code), DVal::t(&display), DVal::t(email), DVal::t(&ts)]),
        audit_stmt(PORTAL_ORIGIN, "signer_auto_created", None, Some(&id), Some(PORTAL_ORIGIN), None, &json!({"email": email, "domain": domain})),
    ]).await.map_err(|e| format!("{e:?}"))?;
    load_signer(repo, &id).await.map_err(|e| format!("{e:?}"))?.ok_or_else(|| "Could not create your person".into())
}

pub(super) async fn google_callback_handler(State(repo): State<ClientRepository>, conn: Conn, headers: HeaderMap, Query(cq): Query<CallbackQuery>) -> Response {
    let sec = secure(&headers);
    let clear = crate::oidc::clear_binding_cookie(sec);
    let fail = |m: &str| with_cookie(portal_redirect(Some(m)), &clear);
    if let Some(e) = cq.error.as_deref() { return fail(&format!("Google sign-in was cancelled ({})", e.chars().take(60).collect::<String>())); }
    let pending = match crate::oidc::take_pending(&headers, cq.state.as_deref().unwrap_or("")) {
        Ok(p) if p.purpose == "esign-portal" => p,
        Ok(_) => return fail("This sign-in was not started here"),
        Err(e) => return fail(&e),
    };
    let s = match portal_settings(&repo).await { Ok(s) => s, Err(_) => return fail("Server error") };
    let cfg = match crate::oidc::Config::from_env() { Ok(c) => c, Err(m) => return fail(&m) };
    let id = match crate::oidc::finish(&cfg, &pending, cq.code.as_deref().unwrap_or("")).await { Ok(i) => i, Err(e) => return fail(&e) };
    google_session_response(&repo, &s, &id, &client_ip(&headers, conn_ref(&conn)), sec).await
}

/// Shared by the callback and tests: a verified identity becomes a portal session.
pub(super) async fn google_session_response(repo: &ClientRepository, s: &PortalSettings, id: &crate::oidc::Identity, ip: &str, sec: bool) -> Response {
    let clear = crate::oidc::clear_binding_cookie(sec);
    let Some(email) = id.email.as_deref() else { return with_cookie(portal_redirect(Some("Your Google account has no verified email address")), &clear) };
    let signer = match signer_for_google(repo, s, email, id.name.as_deref()).await {
        Ok(s) => s,
        Err(m) => {
            audit(repo, PORTAL_ORIGIN, "identify_failed", None, None, Some(PORTAL_ORIGIN), Some(ip), json!({"method": "google", "email": email, "reason": m})).await;
            return with_cookie(portal_redirect(Some(&m)), &clear);
        }
    };
    let method = format!("google:{email}");
    match start_session(repo, &signer, &method, ip).await {
        Ok(token) => with_cookie(with_cookie(portal_redirect(None), &clear), &session_cookie(&token, sec)),
        Err(_) => with_cookie(portal_redirect(Some("Could not start your session")), &clear),
    }
}

pub(super) async fn logout_handler(State(repo): State<ClientRepository>, headers: HeaderMap) -> Response {
    if !csrf_ok(&headers) { return csrf_deny(); }
    if let Some(token) = crate::oidc::cookie_value(&headers, PORTAL_COOKIE) {
        let h = token_hash(&token);
        if let Ok(rows) = q(&repo, "SELECT signer_id FROM esign_sessions WHERE token_hash = ?1 AND origin = ?2 AND ended_at IS NULL", &[DVal::t(&h), DVal::t(PORTAL_ORIGIN)]).await {
            if let Some(r) = rows.first() {
                let _ = tx(&repo, &[
                    st("UPDATE esign_sessions SET ended_at = ?1 WHERE token_hash = ?2", vec![DVal::t(now()), DVal::t(&h)]),
                    audit_stmt(PORTAL_ORIGIN, "signed_out", None, Some(&r[0].s()), Some(PORTAL_ORIGIN), None, &json!({})),
                ]).await;
            }
        }
    }
    with_cookie(Json(json!({"signed_out": true})).into_response(), &clear_cookie(secure(&headers)))
}

// ── What a person may see ───────────────────────────────────────────────────

/// The definition a document was signed with (its latest revision's version).
async fn document_definition(repo: &ClientRepository, doc: &Value) -> Result<Option<Definition>, OpError> {
    let id = doc["id"].as_str().unwrap_or("");
    let rows = q(repo, "SELECT template_version FROM esign_revisions WHERE document_id = ?1 ORDER BY revision DESC LIMIT 1", &[DVal::t(id)]).await?;
    let v = rows.first().and_then(|r| r[0].int()).unwrap_or(1);
    template_version(repo, doc["template_id"].as_str().unwrap_or(""), v).await
}

async fn one_document(repo: &ClientRepository, id: &str) -> Result<Option<Value>, OpError> {
    Ok(find_documents(repo, &DocQuery { id: Some(id.to_string()), limit: Some(1), ..Default::default() }).await?.into_iter().next())
}

/// Documents waiting for a signature this person may give.
async fn waiting_for(repo: &ClientRepository, signer: &SignerRow) -> Result<Vec<Value>, OpError> {
    let rows = q(repo, "SELECT document_id, next_role, state_json FROM esign_workflow WHERE next_role IS NOT NULL ORDER BY updated_at DESC LIMIT 300", &[]).await?;
    let mut out = Vec::new();
    for r in rows {
        let state: Value = serde_json::from_str(&r[2].s()).unwrap_or(Value::Null);
        let signed_by_me = state.as_array().map(|a| a.iter().any(|x| x.pointer("/signer/id").and_then(Value::as_str) == Some(signer.id.as_str()))).unwrap_or(false);
        if signed_by_me { continue; }
        let Some(doc) = one_document(repo, &r[0].s()).await? else { continue };
        let Some(def) = document_definition(repo, &doc).await? else { continue };
        let role = r[1].s();
        if signer.may_sign_role(&def, &role) {
            let mut d = doc;
            d["waiting_role"] = json!(role);
            d["waiting_role_label"] = json!(def.role_label(&role));
            out.push(d);
        }
        if out.len() >= 50 { break; }
    }
    Ok(out)
}

async fn my_documents(repo: &ClientRepository, signer: &SignerRow) -> Result<Vec<Value>, OpError> {
    let mut docs = find_documents(repo, &DocQuery { signer: Some(signer.id.clone()), limit: Some(50), ..Default::default() }).await?;
    let counter = q(repo, "SELECT DISTINCT document_id FROM esign_revisions WHERE signer_id = ?1 LIMIT 50", &[DVal::t(&signer.id)]).await?;
    for r in counter {
        let id = r[0].s();
        if docs.iter().any(|d| d["id"] == json!(id)) { continue; }
        if let Some(d) = one_document(repo, &id).await? { docs.push(d); }
    }
    docs.sort_by(|a, b| b["updated_at"].as_str().cmp(&a["updated_at"].as_str()));
    Ok(docs)
}

fn explicitly_assigned(def: &Definition, s: &SignerRow) -> bool {
    let role = def.first_role();
    def.role_people(&role).iter().any(|c| c.eq_ignore_ascii_case(&s.code)) || { let g = def.role_groups(&role); !g.is_empty() && s.may_sign(&g) }
}

pub(super) async fn me_handler(State(repo): State<ClientRepository>, headers: HeaderMap) -> Response {
    let u = match portal_session(&repo, &headers).await { Ok(u) => u, Err(r) => return r };
    let result: Result<Value, OpError> = async {
        let drafts = layout::list_drafts(&repo, &DraftQuery { limit: Some(50), ..Default::default() }, Some(&u.signer.id)).await?;
        let documents = my_documents(&repo, &u.signer).await?;
        let waiting = waiting_for(&repo, &u.signer).await?;
        let forms: Vec<Value> = list_templates(&repo, false).await?.iter().filter(|t| u.signer.may_sign_def(&t.def)).map(|t| {
            json!({"id": t.id, "name": t.name, "kind": t.kind, "description": t.def.description, "assigned": explicitly_assigned(&t.def, &u.signer), "roles": t.def.signer_roles.len()})
        }).collect();
        Ok(json!({"me": me_json(&u), "drafts": drafts, "documents": documents, "waiting": waiting, "forms": forms}))
    }.await;
    match result { Ok(v) => Json(v).into_response(), Err(e) => e.into_response() }
}

pub(super) async fn template_handler(State(repo): State<ClientRepository>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let u = match portal_session(&repo, &headers).await { Ok(u) => u, Err(r) => return r };
    match load_template(&repo, &id).await {
        Ok(Some(t)) if !t.archived && u.signer.may_sign_def(&t.def) => Json(json!({"template": template_json(&t), "role": t.def.first_role()})).into_response(),
        Ok(_) => deny(StatusCode::NOT_FOUND, "Form not found"),
        Err(e) => e.into_response(),
    }
}

/// What this person may do with a document: None = not theirs to see.
async fn access(repo: &ClientRepository, signer: &SignerRow, id: &str) -> Result<Option<(Value, Definition, Option<String>)>, OpError> {
    let Some(doc) = one_document(repo, id).await? else { return Ok(None) };
    let Some(def) = document_definition(repo, &doc).await? else { return Ok(None) };
    let mine = doc["signer"]["id"] == json!(signer.id);
    let signed_rev = !q(repo, "SELECT 1 FROM esign_revisions WHERE document_id = ?1 AND signer_id = ?2 LIMIT 1", &[DVal::t(id), DVal::t(&signer.id)]).await?.is_empty();
    let next = doc["next_role"].as_str().map(str::to_string);
    let may_next = next.as_ref().filter(|r| !mine && !signed_rev && signer.may_sign_role(&def, r)).cloned();
    if mine || signed_rev || may_next.is_some() { Ok(Some((doc, def, may_next))) } else { Ok(None) }
}

async fn latest_revision(repo: &ClientRepository, id: &str) -> Result<(i64, Value), OpError> {
    let rows = q(repo, "SELECT revision, content_json FROM esign_revisions WHERE document_id = ?1 ORDER BY revision DESC LIMIT 1", &[DVal::t(id)]).await?;
    let r = rows.first().ok_or_else(|| OpError::NotFound("Document not found".into()))?;
    Ok((r[0].int().unwrap_or(1), serde_json::from_str(&r[1].s()).unwrap_or(Value::Null)))
}

fn document_view(doc: &Value, def: &Definition, rev: i64, content: &Value, sign_as: Option<&str>) -> Value {
    json!({
        "document": doc, "definition": def, "revision": rev, "data": content["data"], "roles": content["roles"],
        "sign_as": sign_as, "sign_as_label": sign_as.map(|r| def.role_label(r)),
        "role_fields": sign_as.map(|r| role_keys_for(def, r)),
    })
}

/// Field and table keys a role fills in.
fn role_keys_for(def: &Definition, role: &str) -> Value {
    json!({
        "fields": def.fields.iter().filter(|f| def.field_role(f) == role && f.field_type != "calc" && f.field_type != "signature").map(|f| f.key.clone()).collect::<Vec<_>>(),
        "sections": def.sections.iter().filter(|s| def.section_role(s) == role).map(|s| s.key.clone()).collect::<Vec<_>>(),
    })
}

pub(super) async fn document_handler(State(repo): State<ClientRepository>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let u = match portal_session(&repo, &headers).await { Ok(u) => u, Err(r) => return r };
    let r: Result<Response, OpError> = async {
        let Some((doc, def, may_next)) = access(&repo, &u.signer, &id).await? else { return Ok(deny(StatusCode::NOT_FOUND, "Document not found")) };
        let (rev, content) = latest_revision(&repo, &id).await?;
        let mut v = document_view(&doc, &def, rev, &content, may_next.as_deref());
        let countersigned = content["roles"].as_array().map(|a| a.iter().skip(1).any(|r| r["status"] == json!("signed"))).unwrap_or(false);
        v["can_correct"] = json!(doc["signer"]["id"] == json!(u.signer.id) && !countersigned);
        Ok(Json(v).into_response())
    }.await;
    r.unwrap_or_else(|e| e.into_response())
}

async fn pdf_response(repo: &ClientRepository, id: &str, actor: &str) -> Result<Response, OpError> {
    let rows = q(repo, "SELECT revision, pdf_b64 FROM esign_revisions WHERE document_id = ?1 ORDER BY revision DESC LIMIT 1", &[DVal::t(id)]).await?;
    let r = rows.first().ok_or_else(|| OpError::NotFound("Document not found".into()))?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(r[1].s()).map_err(|e| OpError::Internal(e.to_string()))?;
    audit(repo, actor, "pdf_downloaded", Some(id), None, None, None, json!({"revision": r[0].int()})).await;
    Ok(([(header::CONTENT_TYPE, "application/pdf"), (header::CONTENT_DISPOSITION, "inline; filename=\"document.pdf\""), (header::CACHE_CONTROL, "no-store")], bytes).into_response())
}

pub(super) async fn pdf_handler(State(repo): State<ClientRepository>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let u = match portal_session(&repo, &headers).await { Ok(u) => u, Err(r) => return r };
    match access(&repo, &u.signer, &id).await {
        Ok(Some(_)) => pdf_response(&repo, &id, &format!("{} via portal", u.signer.code)).await.unwrap_or_else(|e| e.into_response()),
        Ok(None) => deny(StatusCode::NOT_FOUND, "Document not found"),
        Err(e) => e.into_response(),
    }
}

pub(super) async fn draft_handler(State(repo): State<ClientRepository>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let u = match portal_session(&repo, &headers).await { Ok(u) => u, Err(r) => return r };
    match layout::load_draft(&repo, &id).await {
        Ok(Some(d)) if d.signer_id == u.signer.id && d.status == "open" => match layout::draft_json(&repo, &d).await {
            Ok(mut v) => { if let Some(o) = v.as_object_mut() { o.remove("entries"); o.remove("source"); } Json(v).into_response() }
            Err(e) => e.into_response(),
        },
        Ok(_) => deny(StatusCode::NOT_FOUND, "Draft not found"),
        Err(e) => e.into_response(),
    }
}

pub(super) async fn compute_handler(State(repo): State<ClientRepository>, headers: HeaderMap, Json(p): Json<ComputePayload>) -> Response {
    if let Err(r) = portal_session(&repo, &headers).await { return r; }
    compute_core(&repo, &p).await
}

async fn portal_sign(repo: &ClientRepository, conn: Conn, headers: HeaderMap, p: SignPayload, existing: Option<String>) -> Response {
    if !csrf_ok(&headers) { return csrf_deny(); }
    let u = match portal_session(repo, &headers).await { Ok(u) => u, Err(r) => return r };
    let ip = client_ip(&headers, conn_ref(&conn));
    let ua = user_agent(&headers);
    let actor = format!("{} via portal", u.signer.code);
    let ctx = SignContext { origin: PORTAL_ORIGIN, actor: &actor, ip: &ip, user_agent: &ua, kiosk_name: None };
    match sign(repo, &ctx, &u.signer, &u.method, &p, existing.as_deref()).await {
        Ok(v) => Json(v).into_response(),
        Err(r) => r,
    }
}

pub(super) async fn sign_handler(State(repo): State<ClientRepository>, conn: Conn, headers: HeaderMap, Json(p): Json<SignPayload>) -> Response {
    portal_sign(&repo, conn, headers, p, None).await
}

pub(super) async fn revise_handler(State(repo): State<ClientRepository>, conn: Conn, headers: HeaderMap, Path(id): Path<String>, Json(p): Json<SignPayload>) -> Response {
    portal_sign(&repo, conn, headers, p, Some(id)).await
}

// ── Links ───────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct LinkRow { pub hash: String, pub purpose: String, pub document_id: Option<String>, pub pending_id: Option<String>, pub email: String, pub role: Option<String>, pub expires_at: String }

pub async fn create_link(repo: &ClientRepository, purpose: &str, document_id: Option<&str>, pending_id: Option<&str>, signer_id: Option<&str>, email: &str, role: Option<&str>, hours: i64, by: &str) -> Result<(String, String), OpError> {
    let token = random_token();
    let expires = (Utc::now() + chrono::Duration::hours(hours)).to_rfc3339();
    x(repo, "INSERT INTO esign_links (token_hash, purpose, document_id, pending_id, signer_id, email, role_key, uses_left, expires_at, created_at, created_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9, ?10)", &[
        DVal::t(token_hash(&token)), DVal::t(purpose), DVal::ot(document_id), DVal::ot(pending_id), DVal::ot(signer_id), DVal::t(email), DVal::ot(role), DVal::t(&expires), DVal::t(now()), DVal::t(by),
    ]).await?;
    Ok((token, expires))
}

pub fn link_url(base: &str, token: &str) -> String { format!("{base}/esign/#link={token}") }

async fn resolve_link(repo: &ClientRepository, headers: &HeaderMap) -> Result<LinkRow, Response> {
    let token = headers.get("x-esign-link").and_then(|v| v.to_str().ok()).unwrap_or("");
    if token.is_empty() || token.len() > 100 { return Err(deny(StatusCode::UNAUTHORIZED, "This link is not valid")); }
    let h = token_hash(token);
    let rows = q(repo, "SELECT purpose, document_id, pending_id, email, role_key, uses_left, expires_at, revoked_at FROM esign_links WHERE token_hash = ?1", &[DVal::t(&h)]).await.map_err(|e| OpError::Internal(e).into_response())?;
    let r = rows.first().ok_or_else(|| deny(StatusCode::UNAUTHORIZED, "This link is not valid"))?;
    if r[7].text().is_some() { return Err(deny(StatusCode::GONE, "This link was withdrawn")); }
    if r[5].int().unwrap_or(0) <= 0 { return Err(deny(StatusCode::GONE, "This link was already used")); }
    if parse_time(&r[6].s()).map(|t| t < Utc::now()).unwrap_or(true) { return Err(deny(StatusCode::GONE, "This link has expired. Ask for a new one.")); }
    Ok(LinkRow { hash: h, purpose: r[0].s(), document_id: r[1].text(), pending_id: r[2].text(), email: r[3].s(), role: r[4].text(), expires_at: r[6].s() })
}

fn consume_stmt(l: &LinkRow) -> DStmt {
    st_expect("UPDATE esign_links SET uses_left = uses_left - 1, used_at = ?1 WHERE token_hash = ?2 AND uses_left > 0", vec![DVal::t(now()), DVal::t(&l.hash)])
}

/// The person a link is addressed to: a staff member with that email, else an
/// outside person (created on first use, never able to sign in anywhere).
async fn link_signer(repo: &ClientRepository, email: &str, name: Option<&str>) -> Result<SignerRow, OpError> {
    let rows = q(repo, &format!("SELECT {SIGNER_COLS} FROM esign_signers WHERE LOWER(email) = ?1 AND active = 1 ORDER BY CASE WHEN kind = 'external' THEN 1 ELSE 0 END LIMIT 1"), &[DVal::t(email)]).await?;
    if let Some(r) = rows.first() { return Ok(signer_from(r)); }
    let id = Uuid::new_v4().to_string();
    let code = format!("X-{}", &random_token().replace(['-', '_'], "").to_ascii_uppercase()[..8]);
    let display = name.map(str::trim).filter(|n| !n.is_empty()).map(|n| n.chars().take(80).collect::<String>()).unwrap_or_else(|| email.to_string());
    let ts = now();
    x(repo, "INSERT INTO esign_signers (id, code, display_name, email, pin_hash, card_hash, active, failed_attempts, locked_until, created_at, updated_at, groups_json, kind) VALUES (?1, ?2, ?3, ?4, NULL, NULL, 1, 0, NULL, ?5, ?5, NULL, 'external')",
        &[DVal::t(&id), DVal::t(&code), DVal::t(&display), DVal::t(email), DVal::t(&ts)]).await?;
    load_signer(repo, &id).await?.ok_or_else(|| OpError::Internal("signer".into()))
}

async fn pending_row(repo: &ClientRepository, id: &str) -> Result<Option<(Value, Map<String, Value>)>, OpError> {
    let rows = q(repo, "SELECT id, entry_id, layout_id, client_id, template_id, name, email, payload_json, status, created_at, confirmed_at, draft_id, document_id FROM esign_pending_entries WHERE id = ?1", &[DVal::t(id)]).await?;
    Ok(rows.first().map(|r| {
        let meta = json!({"id": r[0].s(), "entry_id": r[1].s(), "layout_id": r[2].s(), "client_id": r[3].s(), "template_id": r[4].s(), "name": r[5].s(), "email": r[6].s(), "status": r[8].s(), "created_at": r[9].s(), "confirmed_at": r[10].text(), "draft_id": r[11].text(), "document_id": r[12].text()});
        let payload: Map<String, Value> = serde_json::from_str(&r[7].s()).unwrap_or_default();
        (meta, payload)
    }))
}

pub(super) async fn link_info_handler(State(repo): State<ClientRepository>, headers: HeaderMap) -> Response {
    let l = match resolve_link(&repo, &headers).await { Ok(l) => l, Err(r) => return r };
    let r: Result<Value, OpError> = async {
        match l.purpose.as_str() {
            "sign" | "view" => {
                let id = l.document_id.clone().unwrap_or_default();
                let doc = one_document(&repo, &id).await?.ok_or_else(|| OpError::NotFound("Document not found".into()))?;
                let def = document_definition(&repo, &doc).await?.ok_or_else(|| OpError::NotFound("Form not found".into()))?;
                let (rev, content) = latest_revision(&repo, &id).await?;
                let sign_as = l.role.clone().filter(|r| l.purpose == "sign" && doc["next_role"].as_str() == Some(r.as_str()));
                let mut v = document_view(&doc, &def, rev, &content, sign_as.as_deref());
                v["state"] = json!(if sign_as.is_some() { "countersign" } else if l.purpose == "sign" { "already_signed" } else { "view" });
                v["email"] = json!(l.email);
                v["expires_at"] = json!(l.expires_at);
                audit(&repo, &format!("link:{}", l.email), "link_opened", Some(&id), None, Some("link"), None, json!({"purpose": l.purpose})).await;
                Ok(v)
            }
            "confirm" => {
                let (meta, payload) = pending_row(&repo, l.pending_id.as_deref().unwrap_or("")).await?.ok_or_else(|| OpError::NotFound("Entry not found".into()))?;
                let t = load_template(&repo, meta["template_id"].as_str().unwrap_or("")).await?.ok_or_else(|| OpError::NotFound("Form not found".into()))?;
                let pinned = payload.get("pinned").and_then(Value::as_i64).unwrap_or(t.version);
                let def = template_version(&repo, &t.id, pinned).await?.unwrap_or(t.def.clone());
                let mut v = json!({"state": "confirm", "email": l.email, "name": meta["name"], "form": def.name, "definition": def, "values": payload.get("input"), "signature_required": payload.get("signature_required"), "expires_at": l.expires_at});
                if meta["status"] == json!("confirmed") {
                    if let Some(d) = layout::load_draft(&repo, meta["draft_id"].as_str().unwrap_or("")).await?.filter(|d| d.status == "open") {
                        let mut dj = layout::draft_json(&repo, &d).await?;
                        if let Some(o) = dj.as_object_mut() { o.remove("entries"); o.remove("source"); }
                        v["state"] = json!("sign");
                        v["draft"] = dj;
                    }
                }
                Ok(v)
            }
            _ => Err(OpError::NotFound("Unknown link".into())),
        }
    }.await;
    match r { Ok(v) => Json(v).into_response(), Err(e) => e.into_response() }
}

pub(super) async fn link_pdf_handler(State(repo): State<ClientRepository>, headers: HeaderMap) -> Response {
    let l = match resolve_link(&repo, &headers).await { Ok(l) => l, Err(r) => return r };
    match (l.purpose.as_str(), &l.document_id) {
        ("sign" | "view", Some(id)) => pdf_response(&repo, id, &format!("link:{}", l.email)).await.unwrap_or_else(|e| e.into_response()),
        _ => deny(StatusCode::NOT_FOUND, "No document for this link"),
    }
}

/// Outsider confirms their entry: it becomes a draft to sign, or is sealed now.
pub(super) async fn link_confirm_handler(State(repo): State<ClientRepository>, conn: Conn, headers: HeaderMap) -> Response {
    if !csrf_ok(&headers) { return csrf_deny(); }
    let l = match resolve_link(&repo, &headers).await { Ok(l) => l, Err(r) => return r };
    if l.purpose != "confirm" { return deny(StatusCode::BAD_REQUEST, "This link does not confirm an entry"); }
    let ip = client_ip(&headers, conn_ref(&conn));
    let ua = user_agent(&headers);
    confirm_pending(&repo, &l, &ip, &ua).await
}

pub(super) async fn confirm_pending(repo: &ClientRepository, l: &LinkRow, ip: &str, ua: &str) -> Response {
    let pid = l.pending_id.clone().unwrap_or_default();
    let (meta, payload) = match pending_row(repo, &pid).await { Ok(Some(p)) => p, Ok(None) => return deny(StatusCode::NOT_FOUND, "Entry not found"), Err(e) => return e.into_response() };
    if meta["status"] != json!("pending") { return deny(StatusCode::CONFLICT, "This entry was already confirmed"); }
    let signer = match link_signer(repo, &l.email, meta["name"].as_str()).await { Ok(s) => s, Err(e) => return e.into_response() };
    let t = match load_template(repo, meta["template_id"].as_str().unwrap_or("")).await { Ok(Some(t)) => t, _ => return deny(StatusCode::CONFLICT, "The form is not available any more") };
    let pinned = payload.get("pinned").and_then(Value::as_i64).unwrap_or(t.version);
    let def = match template_version(repo, &t.id, pinned).await { Ok(d) => d.unwrap_or(t.def.clone()), Err(e) => return e.into_response() };
    let input = payload.get("input").cloned().unwrap_or(json!({"fields": {}, "sections": {}}));
    let source = payload.get("source").cloned().unwrap_or(Value::Null);
    let method = format!("email-confirmed:{}", l.email);
    let ts = now();
    if !payload.get("signature_required").and_then(Value::as_bool).unwrap_or(true) {
        let origin = format!("link:{}", l.email);
        let ctx = SignContext { origin: &origin, actor: &origin, ip, user_agent: ua, kiosk_name: None };
        let sp = SignPayload { template_id: Some(t.id.clone()), values: input, consent: true, unsigned: Some("email address confirmed by a single-use link".into()), pinned_version: Some(pinned), source: Some(source), role_authorized: true, ..Default::default() };
        // Claim the pending entry first so a double click cannot seal twice.
        if let Err(e) = tx(repo, &[st_expect("UPDATE esign_pending_entries SET status = 'sealing', confirmed_at = ?1 WHERE id = ?2 AND status = 'pending'", vec![DVal::t(&ts), DVal::t(&pid)]), consume_stmt(l)]).await {
            return match e { TxError::Expectation(_) => deny(StatusCode::CONFLICT, "This entry was already confirmed"), TxError::Other(m) => OpError::Internal(m).into_response() };
        }
        return match sign(repo, &ctx, &signer, &method, &sp, None).await {
            Ok(v) => {
                let doc = v["document_id"].as_str().unwrap_or("").to_string();
                let _ = tx(repo, &[
                    st("UPDATE esign_pending_entries SET status = 'sealed', document_id = ?1 WHERE id = ?2", vec![DVal::t(&doc), DVal::t(&pid)]),
                    st("UPDATE esign_layout_entries SET document_id = ?1, signer_id = ?2 WHERE id = ?3", vec![DVal::t(&doc), DVal::t(&signer.id), DVal::t(meta["entry_id"].as_str().unwrap_or(""))]),
                ]).await;
                Json(json!({"state": "done", "document_id": doc, "message": "Thank you. Your entry is confirmed and recorded."})).into_response()
            }
            Err(r) => {
                let _ = x(repo, "UPDATE esign_pending_entries SET status = 'pending' WHERE id = ?1", &[DVal::t(&pid)]).await;
                let _ = x(repo, "UPDATE esign_links SET uses_left = uses_left + 1 WHERE token_hash = ?1", &[DVal::t(&l.hash)]).await;
                r
            }
        };
    }
    // Signature needed: open a draft for this person; the same link signs it.
    let computed = match template::compute_draft(&def, &input) { Ok(c) => c, Err(errors) => return unprocessable("The entry has problems; send it again from the display", &errors, &[]) };
    let draft_id = Uuid::new_v4().to_string();
    let title = default_title(&def, &computed.data, &signer);
    let content = json!({"values": input, "data": computed.data});
    let r = tx(repo, &[
        st_expect("UPDATE esign_pending_entries SET status = 'confirmed', confirmed_at = ?1, draft_id = ?2 WHERE id = ?3 AND status = 'pending'", vec![DVal::t(&ts), DVal::t(&draft_id), DVal::t(&pid)]),
        st("INSERT INTO esign_drafts (id, template_id, template_version, kind, title, signer_id, period, status, open_key, content_json, signature_required, source_layout_id, source_json, version, document_id, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, 'open', NULL, ?7, 1, ?8, ?9, 1, NULL, ?10, ?10)",
            vec![DVal::t(&draft_id), DVal::t(&t.id), DVal::i(pinned), DVal::t(&def.kind), DVal::t(&title), DVal::t(&signer.id), DVal::t(content.to_string()), DVal::t(meta["layout_id"].as_str().unwrap_or("")), DVal::t(source.to_string()), DVal::t(&ts)]),
        st("UPDATE esign_layout_entries SET draft_id = ?1, signer_id = ?2 WHERE id = ?3", vec![DVal::t(&draft_id), DVal::t(&signer.id), DVal::t(meta["entry_id"].as_str().unwrap_or(""))]),
        audit_stmt(&format!("link:{}", l.email), "external_confirmed", None, Some(&signer.id), Some("link"), Some(ip), &json!({"pending": pid, "draft": draft_id})),
    ]).await;
    match r {
        Ok(_) => match layout::load_draft(repo, &draft_id).await {
            Ok(Some(d)) => match layout::draft_json(repo, &d).await {
                Ok(mut dj) => { if let Some(o) = dj.as_object_mut() { o.remove("entries"); o.remove("source"); } Json(json!({"state": "sign", "draft": dj})).into_response() }
                Err(e) => e.into_response(),
            },
            Ok(None) => deny(StatusCode::NOT_FOUND, "Draft not found"),
            Err(e) => e.into_response(),
        },
        Err(TxError::Expectation(_)) => deny(StatusCode::CONFLICT, "This entry was already confirmed"),
        Err(TxError::Other(m)) => OpError::Internal(m).into_response(),
    }
}

/// Sign through a link: countersign as the link's role, or sign the confirmed draft.
pub(super) async fn link_sign_handler(State(repo): State<ClientRepository>, conn: Conn, headers: HeaderMap, Json(mut p): Json<SignPayload>) -> Response {
    if !csrf_ok(&headers) { return csrf_deny(); }
    let l = match resolve_link(&repo, &headers).await { Ok(l) => l, Err(r) => return r };
    let ip = client_ip(&headers, conn_ref(&conn));
    let ua = user_agent(&headers);
    let origin = format!("link:{}", l.email);
    let ctx = SignContext { origin: &origin, actor: &origin, ip: &ip, user_agent: &ua, kiosk_name: None };
    let method = format!("email-link:{}", l.email);
    p.role_authorized = true;
    p.unsigned = None;
    p.source = None;
    p.pinned_version = None;
    let (existing, pid, signer) = match l.purpose.as_str() {
        "sign" => {
            let Some(role) = l.role.clone() else { return deny(StatusCode::BAD_REQUEST, "This link has no role") };
            p.role = Some(role);
            p.draft_id = None;
            let signer = match link_signer(&repo, &l.email, None).await { Ok(s) => s, Err(e) => return e.into_response() };
            (l.document_id.clone(), None, signer)
        }
        "confirm" => {
            let pid = l.pending_id.clone().unwrap_or_default();
            let (meta, _) = match pending_row(&repo, &pid).await { Ok(Some(x)) => x, _ => return deny(StatusCode::NOT_FOUND, "Entry not found") };
            if meta["status"] != json!("confirmed") { return deny(StatusCode::CONFLICT, "Confirm the entry first"); }
            p.draft_id = meta["draft_id"].as_str().map(str::to_string);
            p.role = None;
            let signer = match link_signer(&repo, &l.email, meta["name"].as_str()).await { Ok(s) => s, Err(e) => return e.into_response() };
            (None, Some(pid), signer)
        }
        _ => return deny(StatusCode::BAD_REQUEST, "This link cannot sign"),
    };
    if let Err(e) = tx(&repo, &[consume_stmt(&l)]).await {
        return match e { TxError::Expectation(_) => deny(StatusCode::GONE, "This link was already used"), TxError::Other(m) => OpError::Internal(m).into_response() };
    }
    match sign(&repo, &ctx, &signer, &method, &p, existing.as_deref()).await {
        Ok(v) => {
            if let Some(pid) = pid {
                let _ = x(&repo, "UPDATE esign_pending_entries SET status = 'signed', document_id = ?1 WHERE id = ?2", &[DVal::t(v["document_id"].as_str().unwrap_or("")), DVal::t(&pid)]).await;
            }
            Json(v).into_response()
        }
        Err(r) => {
            // Not signed: the link stays usable.
            let _ = x(&repo, "UPDATE esign_links SET uses_left = uses_left + 1 WHERE token_hash = ?1", &[DVal::t(&l.hash)]).await;
            r
        }
    }
}

// ── Workflow notifications ──────────────────────────────────────────────────

/// After any signature: if the form waits for another role, email that role.
pub fn after_sign(repo: &ClientRepository, result: &Value) {
    let (Some(doc), Some(role)) = (result["document_id"].as_str(), result["next_role"].as_str()) else { return };
    let (repo, doc, role) = (repo.clone(), doc.to_string(), role.to_string());
    tokio::spawn(async move { let _ = notify_role(&repo, &doc, &role, None, "workflow", None).await; });
}

/// Who should be emailed to sign as `role`: the role's fixed address, or the
/// named people and group members who have an email (at most a few).
async fn role_recipients(repo: &ClientRepository, def: &Definition, role: &str) -> Result<Vec<String>, OpError> {
    if let Some(e) = def.role_email(role) { return Ok(vec![e]); }
    let people = def.role_people(role);
    let groups = def.role_groups(role);
    if people.is_empty() && groups.is_empty() { return Ok(vec![]); }
    let rows = q(repo, &format!("SELECT {SIGNER_COLS} FROM esign_signers WHERE active = 1 AND email IS NOT NULL AND (kind IS NULL OR kind <> 'external') LIMIT 2000"), &[]).await?;
    let mut out: Vec<String> = rows.iter().map(|r| signer_from(r)).filter(|s| s.may_sign_role(def, role)).filter_map(|s| s.email).map(|e| e.to_ascii_lowercase()).collect();
    out.sort();
    out.dedup();
    out.truncate(MAX_NOTIFY);
    Ok(out)
}

/// Email signing links for `role` on `doc`. Returns the addresses written to.
/// May a signing link for `role` go to this address? A step limited to a
/// fixed email, groups or people only goes to someone it allows; an open
/// step ("anyone") may go to anyone the admin names, outsiders included.
async fn may_receive(repo: &ClientRepository, def: &Definition, role: &str, email: &str) -> Result<bool, OpError> {
    let fixed = def.role_email(role);
    if fixed.is_none() && def.role_people(role).is_empty() && def.role_groups(role).is_empty() { return Ok(true); }
    if fixed.as_deref().map(|f| f.eq_ignore_ascii_case(email)).unwrap_or(false) { return Ok(true); }
    let rows = q(repo, &format!("SELECT {SIGNER_COLS} FROM esign_signers WHERE LOWER(email) = ?1 AND active = 1 AND (kind IS NULL OR kind <> 'external')"), &[DVal::t(email.to_ascii_lowercase())]).await?;
    Ok(rows.iter().map(|r| signer_from(r)).any(|s| s.may_sign_role(def, role)))
}

pub async fn notify_role(repo: &ClientRepository, doc: &str, role: &str, to: Option<&str>, by: &str, headers: Option<&HeaderMap>) -> Result<Vec<String>, Response> {
    let s = portal_settings(repo).await.map_err(|e| e.into_response())?;
    if to.is_none() && !s.notify_next { return Ok(vec![]); }
    let d = one_document(repo, doc).await.map_err(|e| e.into_response())?.ok_or_else(|| deny(StatusCode::NOT_FOUND, "Document not found"))?;
    if d["next_role"].as_str() != Some(role) { return Err(deny(StatusCode::CONFLICT, "The document is not waiting for that role")); }
    let def = document_definition(repo, &d).await.map_err(|e| e.into_response())?.ok_or_else(|| deny(StatusCode::NOT_FOUND, "Form not found"))?;
    if let Some(e) = to {
        if !may_receive(repo, &def, role, e).await.map_err(|e| e.into_response())? {
            return Err(deny(StatusCode::FORBIDDEN, &format!("{e} is not allowed to sign as {}. Add them to this step in the form, or leave the address blank.", def.role_label(role))));
        }
    }
    let recipients = match to { Some(e) => vec![e.to_string()], None => role_recipients(repo, &def, role).await.map_err(|e| e.into_response())? };
    if recipients.is_empty() {
        audit(repo, by, "link_not_sent", Some(doc), None, None, None, json!({"role": role, "reason": "nobody to email for this role"})).await;
        return Ok(vec![]);
    }
    let Some(base) = base_url(&s, headers) else {
        audit(repo, by, "link_not_sent", Some(doc), None, None, None, json!({"role": role, "reason": "portal address not set"})).await;
        return Err(deny(StatusCode::CONFLICT, "Set the portal address (E-Signatures > Settings) so links can be emailed"));
    };
    let label = def.role_label(role);
    let mut sent = Vec::new();
    let mut last_err = None;
    for email in recipients {
        let (token, expires) = create_link(repo, "sign", Some(doc), None, None, &email, Some(role), SIGN_LINK_HOURS, by).await.map_err(|e| e.into_response())?;
        let who = d["signer"]["name"].as_str().unwrap_or("Someone");
        let m = Message {
            to: email.clone(),
            subject: format!("Please sign: {}", d["title"].as_str().unwrap_or("a form")),
            text: format!("{who} filled in \"{}\" and it now needs your signature as {label}.\n\nOpen this link to review and sign (single use, expires {}):\n{}\n\nIf you did not expect this, ignore this email.\n",
                d["title"].as_str().unwrap_or(""), parse_time(&expires).map(|t| display_time(&t)).unwrap_or(expires.clone()), link_url(&base, &token)),
        };
        match mail::send_logged(repo, "sign_link", Some(doc), &m).await {
            Ok(()) => {
                audit(repo, by, "link_sent", Some(doc), None, None, None, json!({"role": role, "email": email})).await;
                sent.push(email);
            }
            Err(e) => {
                let _ = x(repo, "UPDATE esign_links SET revoked_at = ?1 WHERE token_hash = ?2", &[DVal::t(now()), DVal::t(token_hash(&token))]).await;
                last_err = Some(e);
            }
        }
    }
    match (sent.is_empty(), last_err) {
        (true, Some(e)) => Err((StatusCode::BAD_GATEWAY, Json(json!({"error": format!("The email could not be sent: {e}")}))).into_response()),
        _ => Ok(sent),
    }
}

#[derive(Deserialize)]
pub(super) struct SendLinkPayload { #[serde(default)] email: Option<String>, #[serde(default)] role: Option<String> }

/// Admin: email the signing link for the role a document waits for.
pub(super) async fn send_link_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, headers: HeaderMap, Path(id): Path<String>, Json(p): Json<SendLinkPayload>) -> Response {
    let d = match one_document(&repo, &id).await { Ok(Some(d)) => d, Ok(None) => return deny(StatusCode::NOT_FOUND, "Document not found"), Err(e) => return e.into_response() };
    let Some(next) = d["next_role"].as_str().map(str::to_string) else { return deny(StatusCode::CONFLICT, "This document is not waiting for a signature") };
    if p.role.as_deref().is_some_and(|r| r != next) { return deny(StatusCode::CONFLICT, "The document is waiting for another role"); }
    let email = p.email.map(|e| e.trim().to_ascii_lowercase()).filter(|e| !e.is_empty());
    if let Some(e) = &email { if !mail::valid_email(e) { return deny(StatusCode::BAD_REQUEST, "Enter a valid email address"); } }
    match notify_role(&repo, &id, &next, email.as_deref(), &admin_origin(&principal), Some(&headers)).await {
        Ok(sent) if sent.is_empty() => deny(StatusCode::CONFLICT, "Nobody to email for this role; enter an address"),
        Ok(sent) => Json(json!({"sent": sent})).into_response(),
        Err(r) => r,
    }
}

// ── Settings (admin) ────────────────────────────────────────────────────────

pub(super) async fn get_settings_handler(State(repo): State<ClientRepository>) -> Result<Json<Value>, OpError> {
    let s = portal_settings(&repo).await?;
    Ok(Json(json!({
        "portal": s, "google_configured": crate::oidc::missing_config().is_none(), "google_missing": crate::oidc::missing_config(),
        "google_redirect_uris": std::env::var("SIGNAGE_PUBLIC_URL").ok().map(|b| { let b = b.trim().trim_end_matches('/').to_string(); vec![format!("{b}{}", crate::auth::GOOGLE_ADMIN_CALLBACK), format!("{b}{GOOGLE_PORTAL_CALLBACK}")] }),
        "effective_base_url": base_url(&s, None),
    })))
}

pub(super) async fn put_settings_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Json(p): Json<PortalSettings>) -> Result<Json<Value>, OpError> {
    let s = p.clean().map_err(OpError::Invalid)?;
    mail::put_setting(&repo, "portal", &serde_json::to_value(&s).unwrap_or(Value::Null), &principal.username).await?;
    audit(&repo, &admin_origin(&principal), "portal_settings_saved", None, None, None, None, serde_json::to_value(&s).unwrap_or(Value::Null)).await;
    Ok(Json(json!({"portal": s})))
}

/// Admin: outsider entries waiting for (or past) email confirmation.
pub(super) async fn pending_list_handler(State(repo): State<ClientRepository>) -> Result<Json<Value>, OpError> {
    let rows = q(&repo, "SELECT p.id, p.name, p.email, p.status, p.created_at, p.confirmed_at, p.draft_id, p.document_id, t.name, p.client_id FROM esign_pending_entries p LEFT JOIN esign_templates t ON t.id = p.template_id ORDER BY p.created_at DESC LIMIT 200", &[]).await?;
    Ok(Json(json!({"pending": rows.iter().map(|r| json!({"id": r[0].s(), "name": r[1].s(), "email": r[2].s(), "status": r[3].s(), "created_at": r[4].s(), "confirmed_at": r[5].text(), "draft_id": r[6].text(), "document_id": r[7].text(), "form": r[8].text(), "client_id": r[9].s()})).collect::<Vec<_>>()})))
}

// ── Outsider entries from a display ─────────────────────────────────────────

pub struct ExternalEntry<'a> {
    pub entry_id: &'a str,
    pub layout_id: &'a str,
    pub layout_revision: i64,
    pub client_id: &'a str,
    pub display_index: Option<i64>,
    pub template: &'a TemplateRow,
    pub def: &'a Definition,
    pub pinned: i64,
    pub binding: &'a EsignBinding,
    pub fields: Map<String, Value>,
    pub row: Option<Map<String, Value>>,
    pub section: Option<String>,
    pub name: Option<String>,
    pub email: Option<String>,
    pub collected: DateTime<Utc>,
    pub ip: &'a str,
    pub sent: &'a [String],
    pub table_id: &'a Value,
}

/// An entry from someone outside the organization: kept as pending (not a
/// draft, not a record) until they click the link emailed to the address they
/// typed. Rate-limited per display and per address. The display gets only a
/// status back.
pub async fn external_entry(repo: &ClientRepository, e: ExternalEntry<'_>) -> Result<crate::interactive_data::SubmitOutcome, Response> {
    use crate::interactive_data::SubmitOutcome;
    let mut errors = Vec::new();
    let name = e.name.clone().filter(|n| n.chars().count() >= 2 && n.chars().count() <= 80 && !n.chars().any(char::is_control));
    if name.is_none() { errors.push(layout::fe("$name", "Your name", "Enter your name")); }
    let email = e.email.clone().filter(|m| mail::valid_email(m));
    if email.is_none() { errors.push(layout::fe("$email", "Your email", "Enter a valid email address")); }
    if !errors.is_empty() { return Err(layout::field_errors("Enter your name and email", errors)); }
    let (name, email) = (name.unwrap_or_default(), email.unwrap_or_default());
    let s = portal_settings(repo).await.map_err(|e| e.into_response())?;
    let hour_ago = (Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let count = |sql: &'static str, v: String| { let repo = repo.clone(); let h = hour_ago.clone(); async move { q(&repo, sql, &[DVal::t(v), DVal::t(h)]).await.ok().and_then(|r| r.first().and_then(|r| r[0].int())).unwrap_or(0) } };
    if count("SELECT COUNT(*) FROM esign_pending_entries WHERE client_id = ?1 AND created_at > ?2", e.client_id.to_string()).await >= s.external_per_display_hour {
        return Err(layout::field_errors("Too many entries from this display in the last hour. Try again later.", vec![layout::fe("_form", "Entry", "Too many entries from this display in the last hour. Try again later.")]));
    }
    if count("SELECT COUNT(*) FROM esign_pending_entries WHERE email = ?1 AND created_at > ?2", email.clone()).await >= s.external_per_email_hour {
        return Err(layout::field_errors("Too many entries for this email address in the last hour. Try again later.", vec![layout::fe("$email", "Your email", "Too many entries for this address in the last hour")]));
    }
    let mut input = json!({"fields": Value::Object(e.fields.clone()), "sections": {}});
    if let (Some(row), Some(sec)) = (&e.row, &e.section) { input["sections"][sec] = json!([Value::Object(row.clone())]); }
    let row_index = e.row.as_ref().map(|_| 0usize);
    let check = if e.binding.signature_required { template::compute_draft(e.def, &input) } else { template::compute(e.def, &input) };
    if let Err(errs) = check {
        return Err(layout::field_errors("Please check the highlighted fields", layout::map_errors(errs, e.section.as_deref(), row_index, e.sent)));
    }
    let source = json!({"layout_id": e.layout_id, "layout_revision": e.layout_revision, "client_id": e.client_id, "display_index": e.display_index, "mode": e.binding.mode, "identity": "external", "label": format!("Interactive layout {} (revision {}) on display {} – entered by {} <{}>, outside the organization", e.layout_id, e.layout_revision, e.client_id, name, email)});
    let payload = json!({"input": input, "pinned": e.pinned, "source": source, "signature_required": e.binding.signature_required});
    let pid = Uuid::new_v4().to_string();
    let ts = now();
    let stored: Map<String, Value> = e.fields.iter().map(|(k, v)| (format!("f.{k}"), v.clone())).chain(e.row.iter().flat_map(|r| r.iter().map(|(k, v)| (format!("r.{k}"), v.clone())))).collect();
    let r = tx(repo, &[
        st_expect("INSERT INTO esign_layout_entries (id, draft_id, document_id, template_id, layout_id, layout_revision, client_id, signer_id, identity_method, row_index, values_json, collected_at, received_at) VALUES (?1, NULL, NULL, ?2, ?3, ?4, ?5, 'external:pending', 'external', ?6, ?7, ?8, ?9) ON CONFLICT (id) DO NOTHING",
            vec![DVal::t(e.entry_id), DVal::t(&e.template.id), DVal::t(e.layout_id), DVal::i(e.layout_revision), DVal::t(e.client_id), DVal::oi(row_index.map(|i| i as i64)), DVal::t(Value::Object(stored).to_string()), DVal::t(e.collected.to_rfc3339()), DVal::t(&ts)]),
        st("INSERT INTO esign_pending_entries (id, entry_id, layout_id, client_id, template_id, name, email, payload_json, status, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?9)",
            vec![DVal::t(&pid), DVal::t(e.entry_id), DVal::t(e.layout_id), DVal::t(e.client_id), DVal::t(&e.template.id), DVal::t(&name), DVal::t(&email), DVal::t(payload.to_string()), DVal::t(&ts)]),
        audit_stmt(&format!("layout:{}", e.client_id), "external_pending", None, None, Some(&format!("layout:{}", e.client_id)), Some(e.ip), &json!({"pending": pid, "entry": e.entry_id, "template": e.template.slug, "email": email})),
    ]).await;
    match r {
        Ok(_) => {}
        Err(TxError::Expectation(_)) => return Ok(SubmitOutcome::Duplicate(json!({"status": "duplicate", "id": e.entry_id, "table_id": e.table_id}))),
        Err(TxError::Other(m)) => return Err(OpError::Internal(m).into_response()),
    }
    let (repo2, pid2, email2, form) = (repo.clone(), pid.clone(), email.clone(), e.def.name.clone());
    tokio::spawn(async move { let _ = send_confirmation(&repo2, &pid2, &email2, &form).await; });
    Ok(SubmitOutcome::Saved(json!({"status": "saved", "id": e.entry_id, "table_id": e.table_id, "schema_version": e.pinned, "layout_revision": e.layout_revision, "pending_confirmation": true, "message": "Almost done: open the link we emailed you to confirm this entry."})))
}

pub async fn send_confirmation(repo: &ClientRepository, pending_id: &str, email: &str, form: &str) -> Result<(), String> {
    let s = portal_settings(repo).await.map_err(|e| format!("{e:?}"))?;
    let Some(base) = base_url(&s, None) else {
        let _ = x(repo, "INSERT INTO esign_mail_log (id, at, to_email, subject, purpose, document_id, status, error) VALUES (?1, ?2, ?3, ?4, 'confirm_link', NULL, 'failed', ?5)", &[DVal::t(Uuid::new_v4().to_string()), DVal::t(now()), DVal::t(email), DVal::t(format!("Confirm your entry: {form}")), DVal::t("Set the portal address under E-Signatures > Settings")]).await;
        return Err("no portal address".into());
    };
    let (token, expires) = create_link(repo, "confirm", None, Some(pending_id), None, email, None, CONFIRM_LINK_HOURS, "display").await.map_err(|e| format!("{e:?}"))?;
    let m = Message {
        to: email.to_string(),
        subject: format!("Confirm your entry: {form}"),
        text: format!("Someone entered \"{form}\" on a display using this email address.\n\nIf it was you, open this link to confirm it (single use, expires {}):\n{}\n\nIf it was not you, ignore this email and the entry will not be used.\n",
            parse_time(&expires).map(|t| display_time(&t)).unwrap_or(expires.clone()), link_url(&base, &token)),
    };
    mail::send_logged(repo, "confirm_link", None, &m).await
}

// ── Pages ───────────────────────────────────────────────────────────────────

pub(super) async fn portal_page_handler() -> Response {
    match tokio::fs::read("static/esign-portal.html").await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache"), (header::REFERRER_POLICY, "no-referrer")], bytes).into_response(),
        Err(_) => deny(StatusCode::NOT_FOUND, "Not found"),
    }
}
