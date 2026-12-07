//! Admin routes of the e-sign bridge (`/api/esign-bridge/*`) and the one open
//! route kiosks poll (`GET /api/esign-bridge/available`, a bare boolean).

use super::*;
use crate::interactive_data::{audit_stmt, tx, OpError, Principal};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, FromRef, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};

const MAX_VERIFY_BYTES: usize = 25 * 1024 * 1024;

fn err(status: u16, msg: impl Into<String>) -> Response {
    (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST), Json(json!({"error": msg.into()}))).into_response()
}

fn bridge_err(e: BridgeError) -> Response {
    match e {
        BridgeError::NotReady(m) => err(409, m),
        BridgeError::Unavailable(m) => err(502, m),
        // A signed e-sign refusal: pass its status and message through (404 stays 404, 422 keeps its field errors).
        BridgeError::Refused(status, v) => (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST), Json(if v.is_object() { v } else { json!({"error": "Refused by the e-sign server"}) })).into_response(),
    }
}

fn admin_only(p: &crate::middleware::AuthenticatedPrincipal) -> Result<(), Response> {
    if p.role == "admin" { Ok(()) } else { Err(err(403, "administrator role required")) }
}

fn need_active() -> Result<(), Response> {
    if addon_active() { Ok(()) } else { Err(err(404, "Not found")) }
}

async fn audit(repo: &ClientRepository, actor: &str, action: &str, detail: Value) {
    let _ = tx(repo, &[audit_stmt(Some(actor), action, None, None, &detail)]).await;
}

async fn status_handler(State(repo): State<ClientRepository>) -> Response {
    let config = load_config(&repo).await.ok().flatten();
    Json(json!({
        "addon_id": ADDON_ID, "addon_active": addon_active(), "builtin_enabled": crate::esign::gate::enabled(), "mode": esign_mode(),
        "paired": config.is_some(), "config": config.map(|c| c.public_view()), "health": health(&repo).await, "queue": queue_counts(&repo).await,
        "signage_version": crate::version::VERSION,
    }))
    .into_response()
}

async fn available_handler(State(repo): State<ClientRepository>) -> Response {
    Json(json!({"available": available(&repo).await})).into_response()
}

async fn probe_handler(axum::Extension(principal): Principal, Json(r): Json<ProbeRequest>) -> Response {
    if let Err(r) = admin_only(&principal).and_then(|_| need_active()) { return r; }
    match probe(&r).await { Ok(v) => Json(v).into_response(), Err(m) => err(400, m) }
}

async fn pair_handler(State(repo): State<ClientRepository>, axum::Extension(principal): Principal, Json(r): Json<PairRequest>) -> Response {
    if let Err(r) = admin_only(&principal).and_then(|_| need_active()) { return r; }
    match pair(&repo, &r, Some(&principal.username)).await {
        Ok(v) => {
            audit(&repo, &principal.username, "esign_bridge.pair", json!({"url": v["config"]["url"], "peer_id": v["config"]["peer_id"], "server_key": v["config"]["server_key_fingerprint"], "ca": v["config"]["ca_fingerprint"]})).await;
            Json(v).into_response()
        }
        Err((status, m)) => {
            audit(&repo, &principal.username, "esign_bridge.pair_failed", json!({"url": r.url, "error": m})).await;
            err(status, m)
        }
    }
}

async fn unpair_handler(State(repo): State<ClientRepository>, axum::Extension(principal): Principal) -> Response {
    if let Err(r) = admin_only(&principal) { return r; }
    let old = load_config(&repo).await.ok().flatten();
    match unpair(&repo).await {
        Ok(()) => {
            audit(&repo, &principal.username, "esign_bridge.unpair", json!({"peer_id": old.as_ref().map(|c| c.peer_id.clone())})).await;
            Json(json!({"paired": false, "note": "Revoke this peer on the e-sign server too (Signage bridge → Revoke)."})).into_response()
        }
        Err(m) => err(500, m),
    }
}

async fn ping_handler(State(repo): State<ClientRepository>) -> Response {
    if let Err(r) = need_active() { return r; }
    match ping(&repo).await {
        Ok(v) => Json(json!({"ok": true, "ping": v, "health": health(&repo).await})).into_response(),
        Err(e) => Json(json!({"ok": false, "error": e.message(), "health": health(&repo).await})).into_response(),
    }
}

async fn drain_handler(State(repo): State<ClientRepository>) -> Response {
    if let Err(r) = need_active() { return r; }
    match drain_now(&repo).await { Ok(n) => Json(json!({"ran": n, "queue": queue_counts(&repo).await})).into_response(), Err(m) => err(500, m) }
}

async fn sync_handler(State(repo): State<ClientRepository>) -> Response {
    if let Err(r) = need_active() { return r; }
    match sync_displays(&repo).await { Ok(n) => Json(json!({"displays": n})).into_response(), Err(e) => bridge_err(e) }
}

async fn templates_handler(State(repo): State<ClientRepository>) -> Response {
    if let Err(r) = need_active() { return r; }
    match templates(&repo).await { Ok(v) => Json(v).into_response(), Err(e) => bridge_err(e) }
}

async fn template_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Response {
    if let Err(r) = need_active() { return r; }
    match template(&repo, &id).await { Ok(v) => Json(v).into_response(), Err(e) => bridge_err(e) }
}

#[derive(Deserialize)]
struct StarterPayload {
    binding: crate::esign::layout::EsignBinding,
    #[serde(default)]
    name: Option<String>,
}

/// Make a signage layout from an e-sign form (widgets already mapped) and bind it.
async fn starter_handler(State(repo): State<ClientRepository>, axum::Extension(principal): Principal, Path(id): Path<String>, Json(p): Json<StarterPayload>) -> Response {
    if let Err(r) = need_active() { return r; }
    if !mode_active() { return err(409, "The built-in E-signatures add-on is on; turn it off to use the E-sign bridge"); }
    let mut b = p.binding;
    b.template_id = id.clone();
    let v = match starter_layout(&repo, &id, &json!(b), p.name.as_deref()).await { Ok(v) => v, Err(e) => return bridge_err(e) };
    let Ok(mut layout) = serde_json::from_value::<crate::models::Layout>(v["layout"].clone()) else { return err(502, "The e-sign server sent a layout this signage server cannot read") };
    let Ok(binding) = serde_json::from_value::<crate::esign::layout::EsignBinding>(v["capture"]["esign"].clone()) else { return err(502, "The e-sign server sent no binding") };
    layout.id = uuid::Uuid::new_v4().to_string();
    crate::layout_normalize::normalize_layout(&mut layout);
    if let Err(e) = repo.save_layout(&layout).await { return err(500, e); }
    let lb = crate::interactive_data::LayoutBinding {
        thank_you_message: Some(if binding.signature_required { "Saved. Sign it later at the e-sign kiosk.".into() } else { "Thank you!".into() }),
        thank_you_seconds: Some(4), idle_seconds: Some(60), esign: Some(binding), ..Default::default()
    };
    if let Err(e) = crate::interactive_data::set_binding(&repo, &layout.id, &lb).await { return err(500, e); }
    audit(&repo, &principal.username, "esign_bridge.starter_layout", json!({"template": id, "layout": layout.id})).await;
    Json(json!({"layout": {"id": layout.id, "name": layout.name}, "binding": lb})).into_response()
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    limit: Option<i64>,
}

/// Recent entries sent (or waiting to be sent) through the bridge, with what e-sign answered.
async fn entries_handler(State(repo): State<ClientRepository>, Query(lq): Query<ListQuery>) -> Response {
    let limit = lq.limit.unwrap_or(50).clamp(1, 500);
    let rows = match q(&repo, "SELECT d.record_id, d.layout_id, d.layout_revision, d.status, d.attempts, d.last_error, d.result_json, d.next_attempt_at, d.created_at, d.delivered_at, l.name FROM layout_deliveries d LEFT JOIN layouts l ON l.id = d.layout_id WHERE d.destination = 'esign' AND (d.payload_json LIKE '%\"bridge\":true%' OR d.result_json LIKE '%\"bridge\":true%') ORDER BY d.created_at DESC LIMIT ?1", &[DVal::i(limit)]).await {
        Ok(r) => r,
        Err(e) => return OpError::Internal(e).into_response(),
    };
    let list: Vec<Value> = rows.iter().map(|r| {
        let result: Value = r[6].text().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        json!({"record_id": r[0].s(), "layout_id": r[1].s(), "layout_revision": r[2].int(), "status": if r[3].s() == "pending" { "queued".into() } else { r[3].s() },
               "attempts": r[4].int().unwrap_or(0), "last_error": r[5].text(), "next_attempt_at": r[7].text(), "created_at": r[8].s(), "delivered_at": r[9].text(), "layout_name": r[10].text(),
               "draft_id": result["draft_id"], "document_id": result["document_id"], "sealed": result["sealed"], "pending_confirmation": result["pending_confirmation"], "duplicate": result["status"] == json!("duplicate")})
    }).collect();
    Json(json!({"entries": list, "queue": queue_counts(&repo).await})).into_response()
}

async fn draft_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Response {
    if let Err(r) = need_active() { return r; }
    match draft(&repo, &id).await { Ok(v) => Json(v).into_response(), Err(e) => bridge_err(e) }
}

async fn document_handler(State(repo): State<ClientRepository>, Path(id): Path<String>) -> Response {
    if let Err(r) = need_active() { return r; }
    match document(&repo, &id).await { Ok(v) => Json(v).into_response(), Err(e) => bridge_err(e) }
}

async fn verify_handler(State(repo): State<ClientRepository>, body: Bytes) -> Response {
    if let Err(r) = need_active() { return r; }
    if body.is_empty() { return err(400, "Send the PDF file as the request body"); }
    match verify_pdf(&repo, &body).await { Ok(v) => Json(v).into_response(), Err(e) => bridge_err(e) }
}

async fn kiosks_handler(State(repo): State<ClientRepository>) -> Response {
    if let Err(r) = need_active() { return r; }
    match kiosks(&repo).await { Ok(v) => Json(v).into_response(), Err(e) => bridge_err(e) }
}

/// "I don't have an e-sign server": how to run the e-sign quick-start next to signage.
/// Signage never runs it itself (no Docker socket); an admin runs the commands as root.
async fn local_deploy_handler() -> Response {
    Json(json!({
        "doc": "docs/esign/bridge.md (I don't have an e-sign server) and the e-sign repository's docs/quick-start.md",
        "requirements": ["Debian 12/13 or Ubuntu 22.04+", "Docker Engine with the compose plugin (official Docker repository)", "2 GB RAM (the image build needs ~1.5 GB once), 5 GB disk"],
        "commands": [
            "sudo git clone https://github.com/Sandvich21/screentra-esign.git /opt/screentra-esign",
            "cd /opt/screentra-esign",
            "# Only if Screentra Cast already uses ports 80/443 on this host: publish e-sign on 8443/8080 instead",
            "# (docker-compose.override.yml: services.caddy.ports: !override [\"8443:443\", \"8080:80\"])",
            "sudo ADMIN_USER=admin deploy/install.sh",
            "sudo cat deploy/secrets/admin-credentials",
            "openssl x509 -in deploy/caddy-root.crt -noout -fingerprint -sha256",
        ],
        "then": [
            "Open the e-sign console (https://<this host>/ or :8443), sign in, open Signage bridge and click Create pairing code.",
            "Back here: E-sign bridge → Pair. Upload deploy/caddy-root.crt, check its fingerprint against the openssl output, enter the code.",
        ],
        "notes": [
            "Signage never runs these for you and is never given Docker access: run them yourself as root on the host.",
            "The e-sign stack has its own PostgreSQL container and volume; it does not touch the signage database.",
        ],
    }))
    .into_response()
}

pub(crate) fn router<S>() -> Router<S>
where
    ClientRepository: FromRef<S>,
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/esign-bridge/status", get(status_handler))
        .route("/api/esign-bridge/available", get(available_handler))
        .route("/api/esign-bridge/local-deploy", get(local_deploy_handler))
        .route("/api/esign-bridge/probe", post(probe_handler))
        .route("/api/esign-bridge/pair", post(pair_handler))
        .route("/api/esign-bridge/unpair", post(unpair_handler))
        .route("/api/esign-bridge/ping", post(ping_handler))
        .route("/api/esign-bridge/drain", post(drain_handler))
        .route("/api/esign-bridge/sync-displays", post(sync_handler))
        .route("/api/esign-bridge/templates", get(templates_handler))
        .route("/api/esign-bridge/templates/{id}", get(template_handler))
        .route("/api/esign-bridge/templates/{id}/starter-layout", post(starter_handler))
        .route("/api/esign-bridge/entries", get(entries_handler))
        .route("/api/esign-bridge/drafts/{id}", get(draft_handler))
        .route("/api/esign-bridge/documents/{id}", get(document_handler))
        .route("/api/esign-bridge/verify", post(verify_handler).layer(DefaultBodyLimit::max(MAX_VERIFY_BYTES)))
        .route("/api/esign-bridge/kiosks", get(kiosks_handler))
}
