//! E-sign bridge tests against a small in-process e-sign server that implements the
//! bridge API's trust rules (discovery, one-time pairing code, signed requests with
//! the ±300 s window and single-use nonces, signed responses), plus switches for an
//! outage (an unsigned 502 like a proxy in front of a stopped server), a forged
//! answer and a replayed answer. Needs PostgreSQL (`tools/test-postgres.sh`).

use super::client::{self, PeerKey};
use super::*;
use crate::interactive_data::{SubmitOutcome, SubmitPayload};
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{Path as AxPath, Request, State as AxState},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use serde_json::Map;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

// ── Fake e-sign ─────────────────────────────────────────────────────────────

#[derive(Default)]
struct FakeState {
    peers: HashMap<String, Vec<u8>>,
    codes: HashSet<String>,
    nonces: HashSet<String>,
    entries: HashMap<String, Value>,
    displays: Vec<Value>,
    last_signed: Option<(HeaderValue, Bytes, StatusCode)>,
    bad_request_sigs: usize,
}

#[derive(Clone)]
struct Fake {
    key: Arc<PeerKey>,
    other_key: Arc<PeerKey>,
    st: Arc<Mutex<FakeState>>,
    down: Arc<AtomicBool>,
    forge: Arc<AtomicBool>,
    replay: Arc<AtomicBool>,
    entry_posts: Arc<AtomicUsize>,
    /// Answer entries slowly (an e-sign that is still warming up), to make overlapping queue passes overlap.
    slow: Arc<AtomicBool>,
}

fn deny(status: StatusCode, msg: &str) -> Response { (status, Json(json!({"error": msg}))).into_response() }

async fn fake_layer(AxState(f): AxState<Fake>, req: Request, next: axum::middleware::Next) -> Response {
    if f.down.load(Ordering::SeqCst) {
        // What Caddy answers when the e-sign container is stopped: unsigned.
        return (StatusCode::BAD_GATEWAY, "upstream unavailable").into_response();
    }
    let path = req.uri().path().to_string();
    if path == "/api/v1" || path == "/api/v1/pair" { return next.run(req).await; }
    let (parts, body) = req.into_parts();
    let h = |n: &str| parts.headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let (peer, ts, nonce, sig) = (h("x-esign-peer"), h("x-esign-timestamp"), h("x-esign-nonce"), h("x-esign-signature"));
    if peer.is_empty() || nonce.len() < 16 || nonce.len() > 64 || !nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return deny(StatusCode::UNAUTHORIZED, "Signed bridge request required");
    }
    let Ok(t) = ts.parse::<i64>() else { return deny(StatusCode::UNAUTHORIZED, "Bad timestamp") };
    if (chrono::Utc::now().timestamp() - t).abs() > 300 { return deny(StatusCode::UNAUTHORIZED, "Timestamp is too far from server time"); }
    let bytes = to_bytes(body, 1 << 20).await.unwrap();
    let pq = parts.uri.path_and_query().map(|p| p.as_str()).unwrap_or("").to_string();
    let msg = client::canonical_request(&peer, parts.method.as_str(), &pq, &ts, &nonce, &bytes);
    {
        let mut st = f.st.lock().unwrap();
        let Some(pk) = st.peers.get(&peer).cloned() else { return deny(StatusCode::UNAUTHORIZED, "Unknown or revoked peer") };
        if !client::verify_signature(&pk, msg.as_bytes(), &sig) { st.bad_request_sigs += 1; return deny(StatusCode::UNAUTHORIZED, "Bad request signature"); }
        if !st.nonces.insert(nonce.clone()) { return deny(StatusCode::UNAUTHORIZED, "Nonce already used"); }
    }
    let mut req = Request::from_parts(parts, Body::from(bytes));
    req.extensions_mut().insert(peer);
    let resp = next.run(req).await;
    let (mut parts, body) = resp.into_parts();
    let body = to_bytes(body, 1 << 24).await.unwrap();
    if f.replay.load(Ordering::SeqCst) {
        // An attacker answers with an earlier, genuinely signed response (signed over an old nonce).
        let old = f.st.lock().unwrap().last_signed.clone();
        if let Some((sig, b, status)) = old {
            let mut r = Response::new(Body::from(b));
            *r.status_mut() = status;
            r.headers_mut().insert("x-esign-server-signature", sig);
            return r;
        }
    }
    let signer = if f.forge.load(Ordering::SeqCst) { &f.other_key } else { &f.key };
    let sig = HeaderValue::from_str(&signer.sign_b64(client::canonical_response(&nonce, parts.status.as_u16(), &body).as_bytes())).unwrap();
    parts.headers.insert("x-esign-server-signature", sig.clone());
    f.st.lock().unwrap().last_signed = Some((sig, body.clone(), parts.status));
    Response::from_parts(parts, Body::from(body))
}

async fn discovery(AxState(f): AxState<Fake>) -> Json<Value> {
    Json(json!({"api": "screentra-esign-bridge", "api_version": 1, "server_version": "0.1.0-test",
        "server_key": {"public_key": f.key.public_b64(), "fingerprint": client::key_fingerprint(f.key.public())}}))
}

async fn pair_route(AxState(f): AxState<Fake>, Json(b): Json<Value>) -> Response {
    let code = b["code"].as_str().unwrap_or("").to_ascii_uppercase().replace('-', "");
    let pk = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b["public_key"].as_str().unwrap_or("")).unwrap_or_default();
    let mut st = f.st.lock().unwrap();
    if pk.len() != 32 || !st.codes.remove(&code) { return deny(StatusCode::BAD_REQUEST, "Pairing code is wrong, used or expired"); }
    let id = uuid::Uuid::new_v4().to_string();
    st.peers.insert(id.clone(), pk);
    (StatusCode::CREATED, Json(json!({"peer_id": id, "label": b["label"], "api_version": 1, "server_public_key": f.key.public_b64(), "server_key_fingerprint": client::key_fingerprint(f.key.public())}))).into_response()
}

async fn ping_route(req: Request) -> Json<Value> {
    let peer = req.extensions().get::<String>().cloned().unwrap_or_default();
    Json(json!({"peer_id": peer, "label": "x", "server_time": chrono::Utc::now().to_rfc3339(), "api_version": 1}))
}

async fn templates_route() -> Json<Value> {
    Json(json!({"templates": [{"id": "timesheet", "slug": "timesheet", "kind": "timesheet", "name": "Weekly timesheet (remote)", "version": 7}]}))
}

async fn template_route(AxPath(id): AxPath<String>) -> Response {
    if id != "timesheet" { return deny(StatusCode::NOT_FOUND, "Form not found"); }
    Json(json!({"id": "timesheet", "name": "Weekly timesheet (remote)", "version": 7, "definition": {"sections": []}})).into_response()
}

async fn binding_check(Json(b): Json<Value>) -> Response {
    let binding = b["binding"].clone();
    if binding["template_id"] != json!("timesheet") { return deny(StatusCode::BAD_REQUEST, "Choose an e-sign form that exists and is not archived"); }
    let fields: Vec<Value> = b["widgets"].as_array().cloned().unwrap_or_default().iter().filter_map(|w| w["field"].as_str())
        .map(|k| json!({"id": k, "key": k, "label": k, "type": "text", "required": k == "$pin", "config": {}, "default": null, "esign_type": "text"})).collect();
    let errors: Vec<&str> = if b["has_submit"] == json!(true) { vec![] } else { vec!["Add a submit button"] };
    Json(json!({"ok": errors.is_empty(), "errors": errors, "warnings": ["checked remotely"], "binding": binding, "fields": fields,
        "capture": {"esign": binding, "schema_version": 7, "fields": fields, "table_id": null}})).into_response()
}

async fn entries_route(AxState(f): AxState<Fake>, Json(b): Json<Value>) -> Response {
    f.entry_posts.fetch_add(1, Ordering::SeqCst);
    if f.slow.load(Ordering::SeqCst) { tokio::time::sleep(std::time::Duration::from_millis(300)).await; }
    let e = &b["entry"];
    let id = e["id"].as_str().unwrap_or("").to_string();
    if b["capture"]["schema_version"] != json!(7) { return deny(StatusCode::CONFLICT, "The binding is damaged; republish the layout"); }
    let identity = b["capture"]["esign"]["identity"].as_str().unwrap_or("pin");
    if identity == "pin" && e["values"]["$pin"] != json!("4821") {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": "Please check the highlighted fields", "errors": [{"key": "$pin", "label": "PIN", "message": "Wrong code or PIN"}]}))).into_response();
    }
    let mut st = f.st.lock().unwrap();
    if let Some(prev) = st.entries.get(&id) { return (StatusCode::OK, Json(json!({"status": "duplicate", "id": id, "draft_id": prev["draft_id"]}))).into_response(); }
    let draft = format!("draft-{}", &id[..8]);
    st.entries.insert(id.clone(), json!({"draft_id": draft, "body": b}));
    (StatusCode::CREATED, Json(json!({"status": "saved", "id": id, "draft_id": draft}))).into_response()
}

async fn displays_route(AxState(f): AxState<Fake>, Json(b): Json<Value>) -> Json<Value> {
    f.st.lock().unwrap().displays = b["displays"].as_array().cloned().unwrap_or_default();
    Json(json!({"displays": b["displays"].as_array().map(|a| a.len()).unwrap_or(0)}))
}

async fn draft_route(AxPath(id): AxPath<String>) -> Json<Value> { Json(json!({"id": id, "status": "signed", "document_id": "doc-1", "missing": []})) }

async fn verify_route(body: Bytes) -> Json<Value> {
    Json(json!({"valid": body.starts_with(b"%PDF-") && body.ends_with(b"sealed"), "reason": "test"}))
}

async fn start_fake() -> (Fake, String) {
    let f = Fake {
        key: Arc::new(PeerKey::generate().unwrap()), other_key: Arc::new(PeerKey::generate().unwrap()),
        st: Arc::new(Mutex::new(FakeState::default())), down: Default::default(), forge: Default::default(), replay: Default::default(), entry_posts: Default::default(), slow: Default::default(),
    };
    f.st.lock().unwrap().codes.insert("GOODCODE1234".into());
    let app = Router::new()
        .route("/api/v1", get(discovery))
        .route("/api/v1/pair", post(pair_route))
        .route("/api/v1/ping", get(ping_route))
        .route("/api/v1/templates", get(templates_route))
        .route("/api/v1/templates/{id}", get(template_route))
        .route("/api/v1/bindings/check", post(binding_check))
        .route("/api/v1/entries", post(entries_route))
        .route("/api/v1/displays", put(displays_route))
        .route("/api/v1/drafts/{id}", get(draft_route))
        .route("/api/v1/verify", post(verify_route))
        .layer(axum::middleware::from_fn_with_state(f.clone(), fake_layer))
        .with_state(f.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (f, url)
}

// ── Helpers ─────────────────────────────────────────────────────────────────

async fn setup() -> (ClientRepository, Fake, String) {
    force_active_for_test(Some(true));
    let dir = std::env::temp_dir().join(format!("bridge-secrets-{}", uuid::Uuid::new_v4().simple()));
    set_secrets_dir_for_test(Some(dir));
    let repo = crate::test_db::repo().await;
    let (fake, url) = start_fake().await;
    (repo, fake, url)
}

fn pair_req(url: &str, fake: &Fake) -> PairRequest {
    PairRequest { url: url.into(), code: "good-code-1234".into(), label: Some("Test signage".into()), confirm_server_key_fingerprint: client::key_fingerprint(fake.key.public()), allow_plain_http: true, ..Default::default() }
}

async fn paired() -> (ClientRepository, Fake, String) {
    let (repo, fake, url) = setup().await;
    let v = pair(&repo, &pair_req(&url, &fake), Some("admin")).await.expect("pairs");
    assert_eq!(v["ping"]["ok"], json!(true), "{v}");
    (repo, fake, url)
}

/// A starter-style layout (a header field, code + PIN for `pin`) for a timesheet on the e-sign server.
fn bridge_layout(id: &str, identity: &str, name: &str) -> crate::models::Layout {
    let tb = |label: &str, field: &str| json!({"id": uuid::Uuid::new_v4().to_string(), "widget_type": "textbox", "x": 20.0, "y": 14.0, "w": 60.0, "h": 8.0, "z": 2,
        "props": {"label": label, "placeholder": "", "value": "", "data_field_id": field, "masked": field == "$pin"}});
    let mut widgets = vec![tb("Employee", "f.employee")];
    if identity == "pin" { widgets.push(tb("Employee code", "$code")); widgets.push(tb("PIN", "$pin")); }
    widgets.push(json!({"id": uuid::Uuid::new_v4().to_string(), "widget_type": "button", "x": 38.0, "y": 50.0, "w": 24.0, "h": 8.0, "z": 3, "props": {"label": "Submit", "action": "submit_page"}}));
    serde_json::from_value(json!({"id": id, "name": name, "widgets": widgets, "interactive": true, "canvas_orientation": "landscape", "folder_id": null,
        "page_type": "single", "timing_mode": "global", "duration": 15, "shuffle": false, "items": [], "created_at": "2026-12-07T10:00:00Z", "updated_at": "2026-12-07T10:00:00Z"})).unwrap()
}

/// A layout (code + PIN + header field), bound through the bridge and published.
async fn publish(repo: &ClientRepository, identity: &str) -> (String, i64, Value) {
    let b: EsignBinding = serde_json::from_value(json!({"template_id": "timesheet", "mode": "entry", "identity": identity, "period": "none", "signature_required": true})).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut l = bridge_layout(&id, identity, "Bridge entry");
    repo.save_layout(&l).await.unwrap();
    crate::interactive_data::set_binding(repo, &id, &crate::interactive_data::LayoutBinding { esign: Some(b), ..Default::default() }).await.unwrap();
    crate::interactive_data::attach_data_capture(repo, &mut l).await.expect("publish checks pass");
    let cap = l.data_capture.clone().unwrap();
    let rev = repo.publish_layout_revision(&l, Some("tester")).await.unwrap().revision;
    (id, rev, cap)
}

fn entry(layout: &str, rev: i64, values: Value) -> SubmitPayload {
    SubmitPayload { id: uuid::Uuid::new_v4().to_string(), client_id: "display-1".into(), display_index: Some(0), layout_id: layout.into(), layout_revision: Some(rev),
        values: values.as_object().cloned().unwrap(), widget_values: Default::default(), collected_at: Some("2026-12-07T15:00:00Z".into()), consent: None, session_id: None, close_record_id: None }
}

fn clone_payload(p: &SubmitPayload) -> SubmitPayload { serde_json::from_value(serde_json::to_value(p).unwrap()).unwrap() }

async fn submit(repo: &ClientRepository, p: &SubmitPayload) -> Result<(bool, Value), (StatusCode, Value)> {
    match crate::interactive_data::submit_record(repo, clone_payload(p), true, Some("10.0.0.9")).await {
        Ok(SubmitOutcome::Saved(v)) => Ok((true, v)),
        Ok(SubmitOutcome::Duplicate(v)) => Ok((false, v)),
        Err(r) => {
            let status = r.status();
            let b = to_bytes(r.into_body(), 1 << 20).await.unwrap();
            Err((status, serde_json::from_slice(&b).unwrap_or(Value::Null)))
        }
    }
}

async fn delivery(repo: &ClientRepository, record: &str) -> Option<(String, i64, String, String)> {
    q(repo, "SELECT status, attempts, payload_json, COALESCE(result_json, '') FROM layout_deliveries WHERE record_id = ?1 AND destination = 'esign'", &[DVal::t(record)]).await.unwrap()
        .first().map(|r| (r[0].s(), r[1].int().unwrap_or(0), r[2].s(), r[3].s()))
}

// ── Pairing ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn probe_shows_the_server_key_and_warns_about_plain_http() {
    let (_repo, fake, url) = setup().await;
    let v = probe(&ProbeRequest { url: format!("{url}/"), ca_pem: None }).await.unwrap();
    assert_eq!(v["server_key_fingerprint"], json!(client::key_fingerprint(fake.key.public())));
    assert_eq!(v["https"], json!(false));
    assert_eq!(v["ready_to_pair"], json!(true));
    assert!(v["warnings"][0].as_str().unwrap().contains("Plain HTTP"));
    assert!(probe(&ProbeRequest { url: "http://127.0.0.1:9".into(), ca_pem: None }).await.is_err(), "nothing listening");
    assert!(probe(&ProbeRequest { url: url.clone(), ca_pem: Some("not a cert".into()) }).await.is_err());
}

#[tokio::test]
async fn pairing_pins_the_confirmed_key_stores_the_private_key_privately_and_proves_the_signatures() {
    let (repo, fake, url) = setup().await;
    // The admin must confirm the fingerprint that is actually served.
    let mut wrong = pair_req(&url, &fake);
    wrong.confirm_server_key_fingerprint = client::key_fingerprint(fake.other_key.public());
    assert_eq!(pair(&repo, &wrong, None).await.unwrap_err().0, 409);
    // Plain HTTP needs the explicit LAN confirmation.
    let mut http = pair_req(&url, &fake);
    http.allow_plain_http = false;
    assert_eq!(pair(&repo, &http, None).await.unwrap_err().0, 400);
    assert!(load_config(&repo).await.unwrap().is_none(), "nothing saved by refused attempts");

    let v = pair(&repo, &pair_req(&url, &fake), Some("admin")).await.unwrap();
    assert_eq!(v["ping"]["ok"], json!(true), "a signed request went through and the signed answer verified: {v}");
    assert_eq!(v["displays"]["ok"], json!(true));
    let c = load_config(&repo).await.unwrap().unwrap();
    assert_eq!(c.server_key_fingerprint, client::key_fingerprint(fake.key.public()));
    assert!(!serde_json::to_string(&c).unwrap().contains("PRIVATE"), "no private key in the database");
    let path = secrets_dir().join(&c.key_file);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(fake.st.lock().unwrap().bad_request_sigs, 0, "every request signature verified on the e-sign side");
    // One-time code.
    assert_eq!(pair(&repo, &pair_req(&url, &fake), None).await.unwrap_err().0, 400);
    // The public view never shows key material.
    let view = c.public_view().to_string();
    assert!(!view.contains(&c.server_public_key) && !view.contains(&c.key_file));
    // Unpair removes the key and the config.
    unpair(&repo).await.unwrap();
    assert!(load_config(&repo).await.unwrap().is_none());
    assert!(!secrets_dir().join(&c.key_file).exists());
    assert!(matches!(ping(&repo).await, Err(BridgeError::NotReady(_))));
}

#[tokio::test]
async fn nothing_works_while_the_package_is_off() {
    let (repo, _fake, _url) = paired().await;
    assert_eq!(esign_mode(), "bridge");
    assert!(mode_active());
    force_active_for_test(Some(false));
    assert_eq!(esign_mode(), "off");
    assert!(!mode_active());
    assert!(!available(&repo).await);
    assert!(matches!(ping(&repo).await, Err(BridgeError::NotReady(_))));
    force_active_for_test(Some(true));
    assert!(ping(&repo).await.is_ok());
    assert!(available(&repo).await);
}

// ── Signatures and replay ───────────────────────────────────────────────────

#[tokio::test]
async fn forged_and_replayed_answers_are_not_believed() {
    let (repo, fake, _url) = paired().await;
    assert!(ping(&repo).await.is_ok());
    fake.forge.store(true, Ordering::SeqCst);
    let e = ping(&repo).await.unwrap_err();
    assert!(matches!(e, BridgeError::Unavailable(ref m) if m.contains("does not verify")), "{e:?}");
    assert!(!available(&repo).await, "a forged answer counts as e-sign being unreachable");
    fake.forge.store(false, Ordering::SeqCst);
    assert!(ping(&repo).await.is_ok());
    assert!(available(&repo).await);
    // A genuine e-sign signature over an *old* nonce does not verify for a new request.
    fake.replay.store(true, Ordering::SeqCst);
    assert!(matches!(templates(&repo).await, Err(BridgeError::Unavailable(_))));
    fake.replay.store(false, Ordering::SeqCst);
    assert!(templates(&repo).await.is_ok());
}

#[tokio::test]
async fn every_request_has_a_fresh_nonce_and_a_replayed_request_is_refused() {
    let (repo, fake, url) = paired().await;
    for _ in 0..5 { ping(&repo).await.unwrap(); }
    let seen = fake.st.lock().unwrap().nonces.len();
    assert!(seen >= 7, "pair ping + display sync + 5 pings, all different nonces");
    // Re-send one exact signed request: the server refuses the reused nonce (unsigned 401), and our client would not
    // accept that answer as e-sign's anyway.
    let c = load_config(&repo).await.unwrap().unwrap();
    let key = read_key(&c.key_file).unwrap();
    let ts = chrono::Utc::now().timestamp().to_string();
    let nonce = client::new_nonce();
    let sig = key.sign_b64(client::canonical_request(&c.peer_id, "GET", "/api/v1/ping", &ts, &nonce, b"").as_bytes());
    let send = || reqwest::Client::new().get(format!("{url}/api/v1/ping")).header("x-esign-peer", &c.peer_id).header("x-esign-timestamp", &ts).header("x-esign-nonce", &nonce).header("x-esign-signature", &sig).send();
    assert_eq!(send().await.unwrap().status(), 200);
    let again = send().await.unwrap();
    assert_eq!(again.status(), 401);
    assert!(again.headers().get("x-esign-server-signature").is_none());
    // A request signed for another path is refused too.
    let bad = reqwest::Client::new().get(format!("{url}/api/v1/templates")).header("x-esign-peer", &c.peer_id).header("x-esign-timestamp", &ts).header("x-esign-nonce", client::new_nonce()).header("x-esign-signature", &sig).send().await.unwrap();
    assert_eq!(bad.status(), 401);
}

// ── Publish and entries ─────────────────────────────────────────────────────

#[tokio::test]
async fn publish_pins_the_remote_capture_and_entries_reach_esign_once() {
    let (repo, fake, _url) = paired().await;
    let (layout, rev, cap) = publish(&repo, "pin").await;
    assert_eq!(cap["via"], json!("bridge"));
    assert_eq!(cap["bridge_capture"]["schema_version"], json!(7));
    assert_eq!(cap["requires_live_esign"], json!(true));
    assert_eq!(cap["table_name"], json!("Weekly timesheet (remote)"));
    let p = entry(&layout, rev, json!({"$code": "E100", "$pin": "4821", "f.employee": "Ada"}));
    let (saved, v) = submit(&repo, &p).await.expect("delivered");
    assert!(saved);
    assert!(v["draft_id"].as_str().unwrap().starts_with("draft-"));
    let (status, _, payload, result) = delivery(&repo, &p.id).await.unwrap();
    assert_eq!(status, "delivered");
    assert!(!payload.contains("4821"), "no PIN kept");
    assert!(result.contains("\"bridge\":true"));
    // The display resends (spool): e-sign answers duplicate, nothing new.
    let (saved, v) = submit(&repo, &p).await.unwrap();
    assert!(!saved && v["status"] == json!("duplicate"));
    assert_eq!(fake.st.lock().unwrap().entries.len(), 1);
    let sent = fake.st.lock().unwrap().entries[&p.id]["body"].clone();
    assert_eq!(sent["entry"]["layout_revision"], json!(rev));
    assert_eq!(sent["capture"], cap["bridge_capture"]);
    // Wrong PIN: e-sign's 422 with the field errors goes back to the kiosk; nothing is queued.
    let bad = entry(&layout, rev, json!({"$code": "E100", "$pin": "0000"}));
    let (code, body) = submit(&repo, &bad).await.unwrap_err();
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["errors"][0]["key"], json!("$pin"));
    assert!(delivery(&repo, &bad.id).await.is_none());
    // Status back on signage: drafts and documents through the bridge.
    assert_eq!(draft(&repo, v["draft_id"].as_str().unwrap()).await.unwrap()["status"], json!("signed"));
    assert_eq!(verify_pdf(&repo, b"%PDF-1.7 ... sealed").await.unwrap()["valid"], json!(true));
}

#[tokio::test]
async fn publishing_needs_a_reachable_esign_and_shows_its_errors() {
    let (repo, fake, _url) = paired().await;
    fake.down.store(true, Ordering::SeqCst);
    let b: EsignBinding = serde_json::from_value(json!({"template_id": "timesheet", "identity": "anonymous", "period": "none"})).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut l = bridge_layout(&id, "anonymous", "x");
    repo.save_layout(&l).await.unwrap();
    crate::interactive_data::set_binding(&repo, &id, &crate::interactive_data::LayoutBinding { esign: Some(b), ..Default::default() }).await.unwrap();
    let e = crate::interactive_data::attach_data_capture(&repo, &mut l).await.unwrap_err();
    assert!(format!("{e:?}").contains("cannot check the form with the e-sign server"), "{e:?}");
    fake.down.store(false, Ordering::SeqCst);
    assert!(crate::interactive_data::attach_data_capture(&repo, &mut l).await.is_ok());
}

// ── Outage and queue ────────────────────────────────────────────────────────

#[tokio::test]
async fn outage_queues_anonymous_entries_refuses_pin_entries_and_the_queue_drains_once() {
    let (repo, fake, _url) = paired().await;
    let (anon_layout, anon_rev, anon_cap) = publish(&repo, "anonymous").await;
    assert_eq!(anon_cap["requires_live_esign"], json!(false));
    let (pin_layout, pin_rev, _) = publish(&repo, "pin").await;

    fake.down.store(true, Ordering::SeqCst);
    // Anonymous: kept and acknowledged (the kiosk shows its thank-you).
    let a = entry(&anon_layout, anon_rev, json!({"f.employee": "Visitor"}));
    let (saved, v) = submit(&repo, &a).await.expect("kept");
    assert!(saved);
    assert_eq!(v["queued"], json!(true));
    let (status, attempts, payload, _) = delivery(&repo, &a.id).await.unwrap();
    assert_eq!((status.as_str(), attempts), ("pending", 1));
    assert!(payload.contains("\"bridge\":true"));
    // A resend while still down is a duplicate, not a second queue row.
    let (saved, _) = submit(&repo, &a).await.unwrap();
    assert!(!saved);
    // Code + PIN: refused with "signing unavailable" (424, not 5xx so the player does not spool a PIN); nothing kept.
    let p = entry(&pin_layout, pin_rev, json!({"$code": "E100", "$pin": "4821"}));
    let (code, body) = submit(&repo, &p).await.unwrap_err();
    assert_eq!(code, StatusCode::FAILED_DEPENDENCY);
    assert_eq!(body["code"], json!("signing_unavailable"));
    assert!(delivery(&repo, &p.id).await.is_none());
    assert!(!available(&repo).await, "kiosks see signing unavailable");
    assert_eq!(queue_counts(&repo).await["pending"], json!(1));
    // Still down: the worker retries and backs off.
    drain_now(&repo).await.unwrap();
    let (status, attempts, _, _) = delivery(&repo, &a.id).await.unwrap();
    assert_eq!((status.as_str(), attempts), ("pending", 2));

    fake.down.store(false, Ordering::SeqCst);
    assert_eq!(drain_now(&repo).await.unwrap(), 1);
    let (status, _, payload, result) = delivery(&repo, &a.id).await.unwrap();
    assert_eq!(status, "delivered");
    assert_eq!(payload, "{}", "the kept copy is dropped once delivered");
    assert!(result.contains("draft-"));
    assert_eq!(fake.st.lock().unwrap().entries.len(), 1);
    assert_eq!(drain_now(&repo).await.unwrap(), 0, "nothing left");
    assert!(available(&repo).await);
    // Now the PIN entry goes straight through.
    assert!(submit(&repo, &p).await.is_ok());
}

#[tokio::test]
async fn a_recovery_drain_and_the_worker_never_send_the_same_entry_twice() {
    let (repo, fake, _url) = paired().await;
    let (layout, rev, _) = publish(&repo, "anonymous").await;
    fake.down.store(true, Ordering::SeqCst);
    let mut ids = vec![];
    for n in 0..3 {
        let a = entry(&layout, rev, json!({"f.employee": format!("Visitor {n}")}));
        assert!(submit(&repo, &a).await.expect("kept").0);
        ids.push(a.id.clone());
    }
    fake.down.store(false, Ordering::SeqCst);
    fake.slow.store(true, Ordering::SeqCst);
    let before = fake.entry_posts.load(Ordering::SeqCst);
    // The worker's pass (the rows are due) and two recovery drains at the same moment (seen live on ts2:
    // both run on 30-second timers started together).
    x_due_now(&repo).await;
    let (a, b, c) = tokio::join!(crate::destinations::try_run_due(&repo, 25), drain_now(&repo), drain_now(&repo));
    assert_eq!(a.unwrap() + b.unwrap() + c.unwrap(), 3);
    assert_eq!(fake.entry_posts.load(Ordering::SeqCst) - before, 3, "each kept entry is sent once");
    for id in &ids { assert_eq!(delivery(&repo, id).await.unwrap().0, "delivered"); }
    assert_eq!(fake.st.lock().unwrap().entries.len(), 3);
}

async fn x_due_now(repo: &ClientRepository) {
    let _ = x(repo, "UPDATE layout_deliveries SET next_attempt_at = NULL WHERE status = 'pending'", &[]).await;
}

#[tokio::test]
async fn a_damaged_or_refused_entry_fails_without_endless_retries() {
    let (repo, fake, _url) = paired().await;
    let (layout, rev, mut cap) = publish(&repo, "anonymous").await;
    // E-sign says "republish" (409): failed, not retried.
    cap["bridge_capture"]["schema_version"] = json!(1);
    let p = entry(&layout, rev, json!({}));
    let r = crate::destinations::bridge_submit(&repo, clone_payload(&p), rev, &cap, None).await;
    let r = r.err().expect("refused");
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert!(delivery(&repo, &p.id).await.is_none());
    assert_eq!(fake.entry_posts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn displays_are_synced_and_kiosk_availability_is_a_bare_boolean() {
    let (repo, fake, _url) = paired().await;
    x(&repo, "INSERT INTO clients (id, name, address, last_seen) VALUES ('disp-a', 'Shop floor', '10.0.0.5', '2026-12-07T15:00:00Z')", &[]).await.unwrap();
    assert_eq!(sync_displays(&repo).await.unwrap(), 1);
    assert_eq!(fake.st.lock().unwrap().displays[0]["name"], json!("Shop floor"));
    let app = api::router::<ClientRepository>().with_state(repo.clone());
    use tower::ServiceExt;
    let res = app.oneshot(axum::http::Request::get("/api/esign-bridge/available").body(Body::empty()).unwrap()).await.unwrap();
    let b = to_bytes(res.into_body(), 1024).await.unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&b).unwrap(), json!({"available": true}));
}

// ── Several destinations ────────────────────────────────────────────────────

/// A table + the bridge form on one layout (widgets feed both through `dest_fields`).
async fn publish_multi(repo: &ClientRepository, identity: &str) -> (String, i64, Map<String, Value>) {
    use crate::interactive_data::{self as idata, FieldInput, NewTable};
    let (table, fields) = idata::create_table(repo, NewTable {
        name: "Visitors", description: None, source: "test", template_id: None, pii_level: None, slug: None, id: None, kind: "submissions", key_field: None,
        fields: vec![FieldInput { label: Some("Name".into()), field_type: Some("text".into()), required: Some(true), ..Default::default() }],
    }, None).await.unwrap();
    let b: EsignBinding = serde_json::from_value(json!({"template_id": "timesheet", "mode": "entry", "identity": identity, "period": "none"})).unwrap();
    let mut w = Map::new();
    for k in ["name", "code", "pin"] { w.insert(k.into(), json!(uuid::Uuid::new_v4().to_string())); }
    let id = |k: &str| w[k].as_str().unwrap().to_string();
    let tb = |wid: String, label: &str, dest: Value| json!({"id": wid, "widget_type": "textbox", "x": 5.0, "y": 10.0, "w": 40.0, "h": 8.0, "z": 2, "props": {"label": label, "placeholder": "", "value": "", "dest_fields": dest}});
    let mut widgets = vec![tb(id("name"), "Name", json!({"data": fields[0].id, "esign": "f.employee"}))];
    if identity == "pin" { widgets.push(tb(id("code"), "Code", json!({"esign": "$code"}))); widgets.push(tb(id("pin"), "PIN", json!({"esign": "$pin"}))); }
    widgets.push(json!({"id": "btn", "widget_type": "button", "x": 40.0, "y": 80.0, "w": 20.0, "h": 8.0, "z": 3, "props": {"label": "Submit", "action": "submit_page"}}));
    let layout_id = uuid::Uuid::new_v4().to_string();
    let mut l: crate::models::Layout = serde_json::from_value(json!({"id": layout_id, "name": "Multi bridge", "widgets": widgets, "interactive": true, "canvas_orientation": "landscape",
        "page_type": "single", "timing_mode": "global", "duration": 15, "shuffle": false, "items": [], "created_at": "2026-12-07T10:00:00Z", "updated_at": "2026-12-07T10:00:00Z"})).unwrap();
    repo.save_layout(&l).await.unwrap();
    let binding = crate::interactive_data::LayoutBinding { table_id: Some(table.id.clone()), esign: Some(b), destinations: Some(vec!["data".into(), "esign".into()]), multi: true, ..Default::default() };
    idata::set_binding(repo, &layout_id, &binding).await.unwrap();
    idata::sync_layout_bindings(repo, &l).await.unwrap();
    idata::attach_data_capture(repo, &mut l).await.expect("publish");
    let rev = repo.publish_layout_revision(&l, Some("tester")).await.unwrap().revision;
    (layout_id, rev, w)
}

fn multi_entry(layout: &str, rev: i64, w: &Map<String, Value>, vals: &[(&str, &str)]) -> SubmitPayload {
    let mut p = entry(layout, rev, json!({}));
    p.widget_values = vals.iter().map(|(k, v)| (w[*k].as_str().unwrap().to_string(), json!(v))).collect();
    p
}

#[tokio::test]
async fn with_several_destinations_the_table_is_saved_and_the_bridge_copy_waits() {
    let (repo, fake, _url) = paired().await;
    let (layout, rev, w) = publish_multi(&repo, "anonymous").await;
    fake.down.store(true, Ordering::SeqCst);
    let p = multi_entry(&layout, rev, &w, &[("name", "Ada")]);
    let (saved, v) = submit(&repo, &p).await.expect("saved");
    assert!(saved, "{v}");
    let by: HashMap<String, String> = v["deliveries"].as_array().unwrap().iter().map(|d| (d["destination"].as_str().unwrap().to_string(), d["status"].as_str().unwrap().to_string())).collect();
    assert_eq!(by["data"], "delivered");
    assert_eq!(by["esign"], "queued");
    assert_eq!(delivery(&repo, &p.id).await.unwrap().0, "pending");
    fake.down.store(false, Ordering::SeqCst);
    drain_now(&repo).await.unwrap();
    assert_eq!(delivery(&repo, &p.id).await.unwrap().0, "delivered");
    let sent = fake.st.lock().unwrap().entries[&p.id]["body"]["entry"]["values"].clone();
    assert_eq!(sent, json!({"f.employee": "Ada"}), "widget values were mapped to the form's field keys");
    // A replay of the whole submission adds nothing anywhere.
    let (saved, _) = submit(&repo, &p).await.unwrap();
    assert!(!saved);
    assert_eq!(q(&repo, "SELECT COUNT(*) FROM data_records", &[]).await.unwrap()[0][0].int(), Some(1));
    assert_eq!(fake.st.lock().unwrap().entries.len(), 1);
}

#[tokio::test]
async fn with_several_destinations_a_pin_entry_during_an_outage_writes_nothing() {
    let (repo, fake, _url) = paired().await;
    let (layout, rev, w) = publish_multi(&repo, "pin").await;
    fake.down.store(true, Ordering::SeqCst);
    let p = multi_entry(&layout, rev, &w, &[("name", "Ada"), ("code", "E100"), ("pin", "4821")]);
    let (code, body) = submit(&repo, &p).await.unwrap_err();
    assert_eq!(code, StatusCode::FAILED_DEPENDENCY, "{body}");
    assert_eq!(body["code"], json!("signing_unavailable"));
    assert_eq!(q(&repo, "SELECT COUNT(*) FROM data_records", &[]).await.unwrap()[0][0].int(), Some(0), "the form goes first, so nothing is half-saved");
    assert_eq!(q(&repo, "SELECT COUNT(*) FROM layout_deliveries", &[]).await.unwrap()[0][0].int(), Some(0));
    fake.down.store(false, Ordering::SeqCst);
    let (saved, v) = submit(&repo, &p).await.expect("goes through once e-sign is back");
    assert!(saved && v["draft_id"].is_string(), "{v}");
}

// ── TLS with a private CA (the e-sign quick-start's Caddy root) ─────────────

#[tokio::test]
async fn https_with_a_private_ca_is_pinned_to_that_ca() {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let (repo, fake, plain_url) = setup().await;
    // CA + a leaf for 127.0.0.1 signed by it; a second, unrelated CA.
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap().signed_by(&leaf_key, &ca, &ca_key).unwrap();
    let other_key = KeyPair::generate().unwrap();
    let mut other_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    other_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let other = other_params.self_signed(&other_key).unwrap();
    // TLS front for the fake (forwards to its plain listener).
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(leaf.pem().into_bytes(), leaf_key.serialize_pem().into_bytes()).await.unwrap();
    let upstream = plain_url.clone();
    let proxy = Router::new().fallback(move |req: Request| {
        let upstream = upstream.clone();
        async move {
            let (parts, body) = req.into_parts();
            let bytes = to_bytes(body, 1 << 20).await.unwrap();
            let mut r = reqwest::Client::new().request(parts.method.clone(), format!("{upstream}{}", parts.uri.path_and_query().unwrap()));
            for (k, v) in parts.headers.iter() { if k != "host" { r = r.header(k, v); } }
            let resp = r.body(bytes.to_vec()).send().await.unwrap();
            let mut out = Response::builder().status(resp.status().as_u16());
            for (k, v) in resp.headers().iter() { out = out.header(k, v); }
            out.body(Body::from(resp.bytes().await.unwrap())).unwrap()
        }
    });
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = std_listener.local_addr().unwrap().port();
    std_listener.set_nonblocking(true).unwrap();
    tokio::spawn(axum_server::from_tcp_rustls(std_listener, tls).unwrap().serve(proxy.into_make_service()));
    let url = format!("https://127.0.0.1:{port}");

    // Unknown CA: not trusted, but the presented chain is shown.
    let v = probe(&ProbeRequest { url: url.clone(), ca_pem: None }).await.unwrap();
    assert_eq!(v["tls_verified"], json!(false), "{v}");
    assert_eq!(v["ready_to_pair"], json!(false));
    assert_eq!(v["presented_chain"][0], json!(client::cert_fingerprint(leaf.der())));
    // The wrong CA: still not trusted.
    let v = probe(&ProbeRequest { url: url.clone(), ca_pem: Some(other.pem()) }).await.unwrap();
    assert_eq!(v["tls_verified"], json!(false));
    // The right CA: trusted; its fingerprint is what the admin compares.
    let v = probe(&ProbeRequest { url: url.clone(), ca_pem: Some(ca.pem()) }).await.unwrap();
    assert_eq!(v["tls_verified"], json!(true), "{v}");
    assert_eq!(v["ca_fingerprints"][0], json!(client::cert_fingerprint(ca.der())));
    let mut req = PairRequest { url: url.clone(), ca_pem: Some(ca.pem()), code: "GOODCODE1234".into(), confirm_server_key_fingerprint: client::key_fingerprint(fake.key.public()), ..Default::default() };
    assert_eq!(pair(&repo, &req, None).await.unwrap_err().0, 400, "the CA fingerprint must be confirmed");
    req.ca_pem = Some(other.pem());
    req.confirm_ca_fingerprint = Some(client::cert_fingerprint(other.der()));
    assert_eq!(pair(&repo, &req, None).await.unwrap_err().0, 502, "a CA that did not issue the server certificate fails the handshake");
    req.ca_pem = Some(ca.pem());
    req.confirm_ca_fingerprint = Some(client::cert_fingerprint(ca.der()).to_lowercase());
    let v = pair(&repo, &req, None).await.unwrap();
    assert_eq!(v["ping"]["ok"], json!(true), "{v}");
    assert_eq!(load_config(&repo).await.unwrap().unwrap().ca_fingerprint, Some(client::cert_fingerprint(ca.der())));
}
