//! Phase 2: multi-role signing, the staff portal, emailed links, SMTP, and
//! entries from outside people confirmed by email.

use super::tests::*;
use super::*;
use serde_json::{json, Value};

fn overtime_def(supervisor: Value) -> Value {
    json!({
        "kind": "overtime", "name": "Overtime request", "consent_text": template::CONSENT_TEXT,
        "fields": [
            {"key": "hours", "label": "Hours", "type": "number", "required": true},
            {"key": "reason", "label": "Reason", "type": "text"},
            {"key": "approved", "label": "Approved", "type": "select", "required": true, "config": {"options": ["Yes", "No"]}, "role": "supervisor"},
            {"key": "po_link", "label": "Purchase link", "type": "link", "role": "supervisor"}
        ],
        "signer_roles": [{"key": "employee", "label": "Employee"}, supervisor]
    })
}

async fn create_form(repo: &ClientRepository, def: Value) -> String {
    let r = send(repo, "POST", "/api/esign/templates", Some(json!({"definition": def})), &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    r.body["template"]["id"].as_str().or(r.body["id"].as_str()).unwrap().to_string()
}

async fn kiosk_login(repo: &ClientRepository, key: &str, code: &str, pin: &str) -> String {
    let id = send(repo, "POST", "/api/esign/kiosk/identify", Some(json!({"code": code, "pin": pin})), &[("x-esign-kiosk", key)]).await;
    assert_eq!(id.status, StatusCode::OK, "{:?}", id.body);
    id.body["token"].as_str().unwrap().to_string()
}

fn typed(name: &str) -> Value { json!({"type": "typed", "text": name}) }

#[test]
fn roles_validate_and_merge_only_the_roles_own_values() {
    let def: template::Definition = serde_json::from_value(overtime_def(json!({"key": "supervisor", "label": "Supervisor"}))).unwrap();
    def.validate().unwrap();
    assert!(def.multi_role());
    let stage0 = def.for_stage(0);
    assert!(!stage0.fields.iter().find(|f| f.key == "approved").unwrap().required, "later roles are not required yet");
    let merged = def.merge_for_role(&json!({"fields": {"hours": 5, "approved": "No"}}), &json!({"fields": {"hours": 99, "approved": "Yes"}}), "supervisor");
    assert_eq!(merged["fields"], json!({"hours": 5, "approved": "Yes"}));
    let mut bad = def.clone();
    bad.fields[2].role = Some("nobody".into());
    assert!(bad.validate().unwrap_err().contains("signer role"));
    let mut five: template::Definition = def.clone();
    for i in 0..4 { five.signer_roles.push(json!({"key": format!("r{i}"), "label": "R"})); }
    assert!(five.validate().is_err());
}

#[tokio::test]
async fn multi_role_form_signs_in_order_and_countersigns() {
    let repo = test_repo().await;
    let (key, ada) = setup(&repo).await;
    let tid = create_form(&repo, overtime_def(json!({"key": "supervisor", "label": "Supervisor", "people": ["E200"]}))).await;
    let h = [("x-esign-kiosk", key.as_str()), ("x-esign-session", ada.as_str())];
    // Ada fills her part; her try at the supervisor's field is ignored.
    let s1 = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"template_id": tid, "values": {"fields": {"hours": 5, "reason": "Boiler", "approved": "Yes"}}, "signature": typed("Ada Lovelace"), "consent": true})), &h).await;
    assert_eq!(s1.status, StatusCode::OK, "{:?}", s1.body);
    assert_eq!(s1.body["status"], json!("in_progress"));
    assert_eq!(s1.body["next_role"], json!("supervisor"));
    assert_eq!(s1.body["data"]["fields"]["approved"], Value::Null);
    let doc = s1.body["document_id"].as_str().unwrap().to_string();
    // Ada cannot approve her own request.
    let selfsign = send(&repo, "POST", &format!("/api/esign/kiosk/documents/{doc}/revisions"), Some(json!({"role": "supervisor", "values": {"fields": {"approved": "Yes"}}, "signature": typed("Ada Lovelace"), "consent": true})), &h).await;
    assert_eq!(selfsign.status, StatusCode::FORBIDDEN, "{:?}", selfsign.body);
    // Grace (the named supervisor) countersigns; she cannot change Ada's hours.
    let grace = kiosk_login(&repo, &key, "E200", "7395").await;
    let g = [("x-esign-kiosk", key.as_str()), ("x-esign-session", grace.as_str())];
    let missing = send(&repo, "POST", &format!("/api/esign/kiosk/documents/{doc}/revisions"), Some(json!({"role": "supervisor", "values": {"fields": {}}, "signature": typed("Grace Hopper"), "consent": true})), &g).await;
    assert_eq!(missing.status, StatusCode::UNPROCESSABLE_ENTITY, "the supervisor's required field");
    let s2 = send(&repo, "POST", &format!("/api/esign/kiosk/documents/{doc}/revisions"), Some(json!({"role": "supervisor", "values": {"fields": {"approved": "Yes", "hours": 99, "po_link": "https://shop.example/item/1"}}, "signature": typed("Grace Hopper"), "consent": true})), &g).await;
    assert_eq!(s2.status, StatusCode::OK, "{:?}", s2.body);
    assert_eq!(s2.body["revision"], json!(2));
    assert_eq!(s2.body["status"], json!("signed"));
    assert_eq!(s2.body["data"]["fields"]["hours"], json!(5.0));
    assert_eq!(s2.body["data"]["fields"]["approved"], json!("Yes"));
    let again = send(&repo, "POST", &format!("/api/esign/kiosk/documents/{doc}/revisions"), Some(json!({"role": "supervisor", "values": {"fields": {"approved": "No"}}, "signature": typed("Grace Hopper"), "consent": true})), &g).await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    // Ada can no longer correct it.
    let ada2 = kiosk_login(&repo, &key, "E100", "4821").await;
    let fix = send(&repo, "POST", &format!("/api/esign/kiosk/documents/{doc}/revisions"), Some(json!({"values": {"fields": {"hours": 6}}, "signature": typed("Ada Lovelace"), "consent": true, "reason": "typo"})), &[("x-esign-kiosk", key.as_str()), ("x-esign-session", ada2.as_str())]).await;
    assert_eq!(fix.status, StatusCode::CONFLICT);
    // Both signatures on the sealed PDF, which verifies.
    let pdf = send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/2/pdf"), None, &[]).await;
    let text = String::from_utf8_lossy(&pdf.bytes).to_string();
    for s in ["(Employee) Tj", "(Supervisor) Tj", "(Ada Lovelace) Tj", "(Grace Hopper) Tj"] { assert!(text.contains(s), "{s} missing"); }
    let v1 = send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/pdf"), None, &[]).await;
    assert!(String::from_utf8_lossy(&v1.bytes).contains("Waiting for this signature"));
    let ver = send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/2/verify"), None, &[]).await;
    assert_eq!(ver.body["valid"], json!(true), "{:?}", ver.body);
    let detail = send(&repo, "GET", &format!("/api/esign/documents/{doc}"), None, &[]).await;
    assert_eq!(detail.body["revisions"][0]["roles"][1]["signer"]["code"], json!("E200"));
    let audit = q(&repo, "SELECT action FROM esign_audit WHERE document_id = ?1", &[DVal::t(&doc)]).await.unwrap();
    assert!(audit.iter().any(|r| r[0].s() == "countersigned"));
}

fn cookie_from(r: &Resp, name: &str) -> String {
    r.headers.get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).find(|c| c.starts_with(&format!("{name}="))).map(|c| c.split(';').next().unwrap().to_string()).unwrap_or_default()
}

#[tokio::test]
async fn portal_sign_in_sees_only_own_work_and_needs_the_csrf_header() {
    let repo = test_repo().await;
    let (key, ada) = setup(&repo).await;
    let tid = create_form(&repo, overtime_def(json!({"key": "supervisor", "label": "Supervisor", "people": ["E200"]}))).await;
    let s1 = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"template_id": tid, "values": {"fields": {"hours": 2}}, "signature": typed("Ada Lovelace"), "consent": true})), &[("x-esign-kiosk", key.as_str()), ("x-esign-session", ada.as_str())]).await;
    let doc = s1.body["document_id"].as_str().unwrap().to_string();

    let no_header = send(&repo, "POST", "/api/esign/portal/pin", Some(json!({"code": "E200", "pin": "7395"})), &[]).await;
    assert_eq!(no_header.status, StatusCode::FORBIDDEN);
    let bad = send(&repo, "POST", "/api/esign/portal/pin", Some(json!({"code": "E200", "pin": "0000"})), &[("x-esign-portal", "1")]).await;
    assert_eq!(bad.status, StatusCode::UNAUTHORIZED);
    let login = send(&repo, "POST", "/api/esign/portal/pin", Some(json!({"code": "E200", "pin": "7395"})), &[("x-esign-portal", "1")]).await;
    assert_eq!(login.status, StatusCode::OK, "{:?}", login.body);
    let set = login.headers.get("set-cookie").unwrap().to_str().unwrap().to_string();
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Lax"), "{set}");
    let c = cookie_from(&login, "esign_portal");
    let me = send(&repo, "GET", "/api/esign/portal/me", None, &[("cookie", &c)]).await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.body["me"]["code"], json!("E200"));
    assert_eq!(me.body["waiting"][0]["id"], json!(doc), "Grace is the supervisor");
    assert_eq!(me.body["waiting"][0]["waiting_role_label"], json!("Supervisor"));
    assert!(me.body["documents"].as_array().unwrap().is_empty(), "Ada's documents are not Grace's");
    // Grace reads it, and signs as supervisor from her phone.
    let d = send(&repo, "GET", &format!("/api/esign/portal/documents/{doc}"), None, &[("cookie", &c)]).await;
    assert_eq!(d.body["sign_as"], json!("supervisor"));
    assert_eq!(d.body["role_fields"]["fields"], json!(["approved", "po_link"]));
    let no_csrf = send(&repo, "POST", &format!("/api/esign/portal/documents/{doc}/revisions"), Some(json!({"role": "supervisor", "values": {"fields": {"approved": "No"}}, "signature": typed("Grace Hopper"), "consent": true})), &[("cookie", &c)]).await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
    let ok = send(&repo, "POST", &format!("/api/esign/portal/documents/{doc}/revisions"), Some(json!({"role": "supervisor", "values": {"fields": {"approved": "No"}}, "signature": typed("Grace Hopper"), "consent": true})), &[("cookie", &c), ("x-esign-portal", "1")]).await;
    assert_eq!(ok.status, StatusCode::OK, "{:?}", ok.body);
    let content = q(&repo, "SELECT content_json FROM esign_revisions WHERE document_id = ?1 AND revision = 2", &[DVal::t(&doc)]).await.unwrap();
    assert!(content[0][0].s().contains("\"identity_method\":\"portal:code+pin\""));
    let pdf = send(&repo, "GET", &format!("/api/esign/portal/documents/{doc}/pdf"), None, &[("cookie", &c)]).await;
    assert!(pdf.bytes.starts_with(b"%PDF-"));
    assert!(String::from_utf8_lossy(&pdf.bytes).contains("Staff portal"));
    // A stranger's document stays hidden; signing out ends the session.
    let other = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"template_id": "requisition", "values": requisition_values(), "signature": typed("Ada Lovelace"), "consent": true})), &[("x-esign-kiosk", key.as_str()), ("x-esign-session", kiosk_login(&repo, &key, "E100", "4821").await.as_str())]).await;
    let other_id = other.body["document_id"].as_str().unwrap().to_string();
    assert_eq!(send(&repo, "GET", &format!("/api/esign/portal/documents/{other_id}"), None, &[("cookie", &c)]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&repo, "GET", &format!("/api/esign/portal/documents/{other_id}/pdf"), None, &[("cookie", &c)]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(send(&repo, "POST", "/api/esign/portal/logout", None, &[("cookie", &c), ("x-esign-portal", "1")]).await.status, StatusCode::OK);
    assert_eq!(send(&repo, "GET", "/api/esign/portal/me", None, &[("cookie", &c)]).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&repo, "GET", "/api/esign/portal/me", None, &[]).await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn google_identity_is_the_verified_email_matched_to_people() {
    let repo = test_repo().await;
    setup(&repo).await;
    let sid = send(&repo, "GET", "/api/esign/signers", None, &[]).await.body["signers"].as_array().unwrap().iter().find(|s| s["code"] == json!("E200")).unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(send(&repo, "PATCH", &format!("/api/esign/signers/{sid}"), Some(json!({"email": "Grace@Example.org"})), &[]).await.status, StatusCode::OK);
    let s = portal::PortalSettings::default();
    let ident = |email: Option<&str>| crate::oidc::Identity { sub: "1".into(), email: email.map(str::to_string), name: Some("New Person".into()), hd: None };
    let r = portal::google_session_response(&repo, &s, &ident(Some("grace@example.org")), "10.0.0.1", true).await;
    assert_eq!(r.headers().get("location").unwrap(), "/esign/");
    let cookie = r.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).find(|c| c.starts_with("esign_portal=")).unwrap().to_string();
    assert!(cookie.contains("Secure"));
    let c = cookie.split(';').next().unwrap().to_string();
    let me = send(&repo, "GET", "/api/esign/portal/me", None, &[("cookie", &c)]).await;
    assert_eq!(me.body["me"]["code"], json!("E200"));
    assert_eq!(me.body["me"]["method"], json!("google:grace@example.org"));
    // Unknown, unverified, or shared addresses do not get in.
    let unknown = portal::google_session_response(&repo, &s, &ident(Some("who@else.org")), "10.0.0.1", true).await;
    assert!(unknown.headers().get("location").unwrap().to_str().unwrap().starts_with("/esign/?error=No+one"), "{:?}", unknown.headers().get("location"));
    let unverified = portal::google_session_response(&repo, &s, &ident(None), "10.0.0.1", true).await;
    assert!(unverified.headers().get("location").unwrap().to_str().unwrap().contains("verified"));
    assert_eq!(send(&repo, "POST", "/api/esign/signers", Some(json!({"code": "E300", "name": "Third", "pin": "1357", "email": "x@example.com"})), &[]).await.status, StatusCode::OK);
    let shared = portal::google_session_response(&repo, &s, &ident(Some("x@example.com")), "10.0.0.1", true).await;
    assert!(shared.headers().get("location").unwrap().to_str().unwrap().contains("More+than+one"));
    // Auto-create for an allowed domain.
    let mut auto = s.clone();
    auto.auto_create_domains = vec!["corp.example".into()];
    let created = portal::google_session_response(&repo, &auto, &ident(Some("newbie@corp.example")), "10.0.0.1", false).await;
    assert_eq!(created.headers().get("location").unwrap(), "/esign/");
    let people = send(&repo, "GET", "/api/esign/signers", None, &[]).await;
    let p = people.body["signers"].as_array().unwrap().iter().find(|s| s["email"] == json!("newbie@corp.example")).expect("created");
    assert_eq!(p["name"], json!("New Person"));
    assert_eq!(p["has_pin"], json!(false));
}

async fn mail_setup(repo: &ClientRepository) -> std::sync::Arc<mail::sink::Sink> {
    let (sink, port) = mail::sink::start().await;
    let r = send(repo, "PUT", "/api/esign/settings/smtp", Some(json!({"host": "127.0.0.1", "port": port, "security": "none", "username": "relay", "from_email": "esign@example.com", "from_name": "E-sign", "password": "s3cret-pass"})), &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert!(!r.body.to_string().contains("s3cret-pass"), "the password is never sent back");
    assert_eq!(r.body["has_password"], json!(true));
    let p = send(repo, "PUT", "/api/esign/settings/portal", Some(json!({"base_url": "https://signage.example.test", "external_per_email_hour": 2})), &[]).await;
    assert_eq!(p.status, StatusCode::OK, "{:?}", p.body);
    sink
}

async fn wait_for_mail(sink: &mail::sink::Sink, to: &str, n: usize) -> String {
    for _ in 0..100 {
        let got: Vec<String> = sink.bodies().into_iter().filter(|(t, _)| t == to).map(|(_, b)| b).collect();
        if got.len() >= n { return got[n - 1].clone(); }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no mail to {to}");
}

fn token_in(body: &str) -> String {
    let at = body.find("#link=").expect("link in mail") + 6;
    body[at..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect()
}

#[tokio::test]
async fn smtp_settings_send_a_test_and_hide_the_password() {
    let repo = test_repo().await;
    let sink = mail_setup(&repo).await;
    let g = send(&repo, "GET", "/api/esign/settings/smtp", None, &[]).await;
    assert_eq!(g.body["smtp"]["host"], json!("127.0.0.1"));
    assert!(!g.body.to_string().contains("s3cret"));
    let t = send(&repo, "POST", "/api/esign/settings/smtp/test", Some(json!({"to": "admin@example.com"})), &[]).await;
    assert_eq!(t.status, StatusCode::OK, "{:?}", t.body);
    assert!(wait_for_mail(&sink, "admin@example.com", 1).await.contains("test from the Screentra e-sign"));
    let g = send(&repo, "GET", "/api/esign/settings/smtp", None, &[]).await;
    assert_eq!(g.body["log"][0]["status"], json!("sent"));
    // Passwords are only sent encrypted to a remote server.
    let r = send(&repo, "PUT", "/api/esign/settings/smtp", Some(json!({"host": "smtp.example.com", "port": 25, "security": "none", "username": "u", "from_email": "a@example.com"})), &[]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn emailed_link_lets_the_next_role_sign_once() {
    let repo = test_repo().await;
    let sink = mail_setup(&repo).await;
    let (key, ada) = setup(&repo).await;
    let tid = create_form(&repo, overtime_def(json!({"key": "supervisor", "label": "Buyer", "email": "buyer@supplier.example"}))).await;
    let s1 = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"template_id": tid, "values": {"fields": {"hours": 3}}, "signature": typed("Ada Lovelace"), "consent": true})), &[("x-esign-kiosk", key.as_str()), ("x-esign-session", ada.as_str())]).await;
    assert_eq!(s1.status, StatusCode::OK, "{:?}", s1.body);
    let doc = s1.body["document_id"].as_str().unwrap().to_string();
    let body = wait_for_mail(&sink, "buyer@supplier.example", 1).await;
    let stranger = send(&repo, "POST", &format!("/api/esign/documents/{doc}/send-link"), Some(json!({"email": "someone@else.example"})), &[]).await;
    assert_eq!(stranger.status, StatusCode::FORBIDDEN, "a step with a fixed address only goes there");
    assert!(body.contains("as Buyer") && body.contains("https://signage.example.test/esign/#link="), "{body}");
    let token = token_in(&body);
    let stored = q(&repo, "SELECT token_hash FROM esign_links", &[]).await.unwrap();
    assert!(stored.iter().all(|r| r[0].s() != token), "only the hash is stored");
    let lh = [("x-esign-link", token.as_str())];
    let info = send(&repo, "GET", "/api/esign/link/info", None, &lh).await;
    assert_eq!(info.status, StatusCode::OK, "{:?}", info.body);
    assert_eq!(info.body["state"], json!("countersign"));
    assert_eq!(info.body["sign_as_label"], json!("Buyer"));
    assert!(send(&repo, "GET", "/api/esign/link/pdf", None, &lh).await.bytes.starts_with(b"%PDF-"));
    let payload = json!({"values": {"fields": {"approved": "Yes", "po_link": "https://supplier.example/po/77"}}, "signature": typed("Bob Buyer"), "consent": true});
    assert_eq!(send(&repo, "POST", "/api/esign/link/sign", Some(payload.clone()), &lh).await.status, StatusCode::FORBIDDEN, "needs the page header");
    let mut lhc = lh.to_vec();
    lhc.push(("x-esign-portal", "1"));
    let ok = send(&repo, "POST", "/api/esign/link/sign", Some(payload.clone()), &lhc).await;
    assert_eq!(ok.status, StatusCode::OK, "{:?}", ok.body);
    assert_eq!(ok.body["status"], json!("signed"));
    assert_eq!(ok.body["data"]["fields"]["po_link"], json!("https://supplier.example/po/77"));
    let reuse = send(&repo, "POST", "/api/esign/link/sign", Some(payload), &lhc).await;
    assert_eq!(reuse.status, StatusCode::GONE, "single use");
    let content = q(&repo, "SELECT content_json FROM esign_revisions WHERE document_id = ?1 AND revision = 2", &[DVal::t(&doc)]).await.unwrap();
    let c: Value = serde_json::from_str(&content[0][0].s()).unwrap();
    assert_eq!(c["identity_method"], json!("email-link:buyer@supplier.example"));
    assert_eq!(c["roles"][1]["signer"]["external"], json!(true));
    // Expired links and admin re-sends.
    let (old, _) = portal::create_link(&repo, "view", Some(&doc), None, None, "x@example.com", None, -1, "test").await.unwrap();
    assert_eq!(send(&repo, "GET", "/api/esign/link/info", None, &[("x-esign-link", old.as_str())]).await.status, StatusCode::GONE);
    assert_eq!(send(&repo, "GET", "/api/esign/link/info", None, &[("x-esign-link", "nonsense")]).await.status, StatusCode::UNAUTHORIZED);
    let resend = send(&repo, "POST", &format!("/api/esign/documents/{doc}/send-link"), Some(json!({})), &[]).await;
    assert_eq!(resend.status, StatusCode::CONFLICT, "complete: nothing to send");
}

#[tokio::test]
async fn outsider_entries_count_only_after_the_emailed_confirmation() {
    let repo = test_repo().await;
    let sink = mail_setup(&repo).await;
    let (layout_id, rev) = publish_bound_layout(&repo, "requisition", json!({"mode": "entry", "section": "items", "identity": "external", "signature_required": false})).await;
    let vals = |email: &str| json!({"$name": "Eve Visitor", "$email": email, "f.department": "Lobby", "r.description": "Chair", "r.qty": 2, "r.unit_price": 10});
    let mut missing = vals("eve@outside.example");
    missing.as_object_mut().unwrap().remove("$email");
    let (code, body) = submit_entry(&repo, &entry(&layout_id, rev, "lobby-1", "2026-12-06T15:00:00Z", missing)).await.unwrap_err();
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["errors"][0]["key"], json!("$email"));
    let (saved, v) = submit_entry(&repo, &entry(&layout_id, rev, "lobby-1", "2026-12-06T15:00:00Z", vals("Eve@Outside.example"))).await.expect("saved");
    assert!(saved);
    assert_eq!(v["pending_confirmation"], json!(true));
    // The display learns nothing about stored entries.
    let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
    for k in &keys { assert!(["status", "id", "table_id", "schema_version", "layout_revision", "pending_confirmation", "message"].contains(&k.as_str()), "unexpected {k}"); }
    assert!(!v.to_string().contains("Chair") && !v.to_string().contains("Eve"));
    assert_eq!(send(&repo, "GET", "/api/esign/documents", None, &[]).await.body["documents"].as_array().unwrap().len(), 0, "pending, not a record");
    let pend = send(&repo, "GET", "/api/esign/pending", None, &[]).await;
    assert_eq!(pend.body["pending"][0]["status"], json!("pending"));
    let body = wait_for_mail(&sink, "eve@outside.example", 1).await;
    let token = token_in(&body);
    let info = send(&repo, "GET", "/api/esign/link/info", None, &[("x-esign-link", token.as_str())]).await;
    assert_eq!(info.body["state"], json!("confirm"));
    assert_eq!(info.body["name"], json!("Eve Visitor"));
    let conf = send(&repo, "POST", "/api/esign/link/confirm", None, &[("x-esign-link", token.as_str()), ("x-esign-portal", "1")]).await;
    assert_eq!(conf.status, StatusCode::OK, "{:?}", conf.body);
    assert_eq!(conf.body["state"], json!("done"));
    let docs = send(&repo, "GET", "/api/esign/documents", None, &[]).await;
    assert_eq!(docs.body["documents"][0]["signer"]["name"], json!("Eve Visitor"));
    assert_eq!(send(&repo, "POST", "/api/esign/link/confirm", None, &[("x-esign-link", token.as_str()), ("x-esign-portal", "1")]).await.status, StatusCode::GONE);
    // Outsiders never get a portal or kiosk identity.
    let signers = send(&repo, "GET", "/api/esign/signers", None, &[]).await;
    let eve = signers.body["signers"].as_array().unwrap().iter().find(|s| s["email"] == json!("eve@outside.example")).unwrap().clone();
    assert_eq!(eve["external"], json!(true));
    assert_eq!(eve["has_pin"], json!(false));
    // Rate limit per address (set to 2 an hour in mail_setup).
    submit_entry(&repo, &entry(&layout_id, rev, "lobby-1", "2026-12-06T15:01:00Z", vals("eve@outside.example"))).await.expect("second");
    let (code, body) = submit_entry(&repo, &entry(&layout_id, rev, "lobby-1", "2026-12-06T15:02:00Z", vals("eve@outside.example"))).await.unwrap_err();
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"].as_str().unwrap().contains("Too many"), "{body:?}");
}

#[tokio::test]
async fn outsider_entry_that_needs_a_signature_is_signed_through_the_same_link() {
    let repo = test_repo().await;
    let sink = mail_setup(&repo).await;
    let (layout_id, rev) = publish_bound_layout(&repo, "requisition", json!({"mode": "entry", "section": "items", "identity": "external", "signature_required": true})).await;
    let vals = json!({"$name": "Sam Vendor", "$email": "sam@vendor.example", "f.department": "Lobby", "r.description": "Desk", "r.qty": 1, "r.unit_price": 99});
    submit_entry(&repo, &entry(&layout_id, rev, "lobby-2", "2026-12-06T15:00:00Z", vals)).await.expect("saved");
    let token = token_in(&wait_for_mail(&sink, "sam@vendor.example", 1).await);
    let h = [("x-esign-link", token.as_str()), ("x-esign-portal", "1")];
    let conf = send(&repo, "POST", "/api/esign/link/confirm", None, &h).await;
    assert_eq!(conf.body["state"], json!("sign"), "{:?}", conf.body);
    let draft = conf.body["draft"].clone();
    assert_eq!(draft["values"]["sections"]["items"][0]["description"], json!("Desk"));
    let info = send(&repo, "GET", "/api/esign/link/info", None, &h).await;
    assert_eq!(info.body["state"], json!("sign"));
    let s = send(&repo, "POST", "/api/esign/link/sign", Some(json!({"draft_version": draft["version"], "values": draft["values"], "signature": typed("Sam Vendor"), "consent": true})), &h).await;
    assert_eq!(s.status, StatusCode::OK, "{:?}", s.body);
    let pdf = send(&repo, "GET", &format!("/api/esign/documents/{}/revisions/1/pdf", s.body["document_id"].as_str().unwrap()), None, &[]).await;
    let text = String::from_utf8_lossy(&pdf.bytes).to_string();
    assert!(text.contains("Outside the organization") && text.contains("Emailed link"));
    assert_eq!(send(&repo, "GET", "/api/esign/link/info", None, &h).await.status, StatusCode::GONE);
}

fn counts(repo: &ClientRepository) -> impl std::future::Future<Output = Vec<i64>> + '_ {
    async { sandbox::record_counts(repo).await.unwrap() }
}

fn typed_sig(name: &str) -> Value { json!({"type": "typed", "text": name}) }

fn entry_json(p: crate::interactive_data::SubmitPayload) -> Value {
    json!({"id": p.id, "client_id": p.client_id, "display_index": p.display_index, "layout_id": p.layout_id, "layout_revision": p.layout_revision, "values": p.values, "collected_at": p.collected_at})
}

fn layout_req_values() -> Value {
    json!({"f.department": "Maintenance", "f.tax_rate": 7, "r.description": "Ball valve 3/4\"", "r.link": "https://www.example.com/valve?id=12", "r.qty": 3, "r.unit_price": 12.49})
}


#[tokio::test]
async fn test_form_sandbox_never_writes_real_records() {
    let repo = test_repo().await;
    let (key, ada) = setup(&repo).await;
    let tid = create_form(&repo, overtime_def(json!({"key": "supervisor", "label": "Supervisor", "people": ["E200"]}))).await;

    // An unpublished draft of the same form, with a different required field value path.
    let mut draft = overtime_def(json!({"key": "supervisor", "label": "Supervisor", "people": ["E200"]}));
    draft["name"] = json!("Overtime request (draft name)");
    draft["fields"].as_array_mut().unwrap()[1]["required"] = json!(true); // reason required only in the draft
    let saved = send(&repo, "PUT", &format!("/api/esign/templates/{tid}/draft"), Some(json!({"definition": draft})), &[]).await;
    assert_eq!(saved.status, StatusCode::OK, "{:?}", saved.body);

    let before = counts(&repo).await;
    let info = send(&repo, "GET", &format!("/api/esign/templates/{tid}/test"), None, &[]).await;
    assert_eq!(info.status, StatusCode::OK, "{:?}", info.body);
    assert_eq!(info.body["name"], json!("Overtime request"));
    assert_eq!(info.body["draft"]["definition"]["name"], json!("Overtime request (draft name)"));

    // Published version: reason is optional, so this compute is ok.
    let pub_ok = send(&repo, "POST", "/api/esign/test/compute", Some(json!({"template_id": tid, "source": "published", "values": {"fields": {"hours": 4}}})), &[]).await;
    assert_eq!(pub_ok.status, StatusCode::OK);
    assert_eq!(pub_ok.body["ok"], json!(true), "{:?}", pub_ok.body);
    // Draft version: reason is required.
    let dr_bad = send(&repo, "POST", "/api/esign/test/compute", Some(json!({"template_id": tid, "source": "draft", "values": {"fields": {"hours": 4}}})), &[]).await;
    assert_eq!(dr_bad.status, StatusCode::OK);
    assert_eq!(dr_bad.body["ok"], json!(false), "{:?}", dr_bad.body);
    let dr_ok = send(&repo, "POST", "/api/esign/test/compute", Some(json!({"template_id": tid, "source": "draft", "values": {"fields": {"hours": 4, "reason": "Boiler"}}})), &[]).await;
    assert_eq!(dr_ok.body["ok"], json!(true), "{:?}", dr_ok.body);

    // Step 1 sign on the published form; the supervisor field is ignored.
    let s1 = send(&repo, "POST", "/api/esign/test/sign", Some(json!({
        "template_id": tid, "source": "published", "consent": true,
        "values": {"fields": {"hours": 4, "reason": "Boiler", "approved": "Yes"}},
        "signature": typed_sig("Ada Lovelace"), "signer": {"name": "Ada Lovelace", "code": "E100"}
    })), &[]).await;
    assert_eq!(s1.status, StatusCode::OK, "{:?}", s1.body);
    assert_eq!(s1.body["test"], json!(true));
    assert_eq!(s1.body["status"], json!("in_progress"));
    assert_eq!(s1.body["next_role"], json!("supervisor"));
    assert_eq!(s1.body["data"]["fields"]["approved"], Value::Null);
    let pdf1 = send(&repo, "GET", s1.body["pdf_url"].as_str().unwrap(), None, &[]).await;
    assert_eq!(pdf1.status, StatusCode::OK);
    assert!(pdf1.bytes.starts_with(b"%PDF-"));
    let t1 = String::from_utf8_lossy(&pdf1.bytes);
    assert!(t1.contains("TEST") && t1.contains("NOT VALID"), "watermark missing: {t1}");
    assert!(!t1.contains("ELECTRONICALLY SIGNED"));

    // Cannot skip to the supervisor step with no previous.
    let skip = send(&repo, "POST", "/api/esign/test/sign", Some(json!({
        "template_id": tid, "source": "published", "role": "supervisor", "consent": true,
        "values": {"fields": {"approved": "Yes"}}, "signature": typed_sig("Grace Hopper")
    })), &[]).await;
    assert_eq!(skip.status, StatusCode::CONFLICT, "{:?}", skip.body);

    // Step 2, carrying the previous test state. Cannot change hours.
    let s2 = send(&repo, "POST", "/api/esign/test/sign", Some(json!({
        "template_id": tid, "source": "published", "role": "supervisor", "consent": true,
        "values": {"fields": {"approved": "Yes", "hours": 99}},
        "signature": typed_sig("Grace Hopper"), "signer": {"name": "Grace Hopper", "code": "E200"},
        "previous": {"data": s1.body["data"], "roles": s1.body["roles"]}
    })), &[]).await;
    assert_eq!(s2.status, StatusCode::OK, "{:?}", s2.body);
    assert_eq!(s2.body["status"], json!("signed"));
    assert_eq!(s2.body["data"]["fields"]["hours"], json!(4.0));
    assert_eq!(s2.body["data"]["fields"]["approved"], json!("Yes"));
    let pdf2 = send(&repo, "GET", s2.body["pdf_url"].as_str().unwrap(), None, &[]).await;
    let t2 = String::from_utf8_lossy(&pdf2.bytes);
    assert!(t2.contains("TEST") && t2.contains("Ada Lovelace") && t2.contains("Grace Hopper"));

    // Inline unsaved definition also works.
    let mut inline = overtime_def(json!({"key": "supervisor", "label": "Boss"}));
    inline["name"] = json!("Unsaved edits");
    let s3 = send(&repo, "POST", "/api/esign/test/sign", Some(json!({
        "source": "definition", "definition": inline, "consent": true,
        "values": {"fields": {"hours": 1}}, "signature": typed_sig("Test signer")
    })), &[]).await;
    assert_eq!(s3.status, StatusCode::OK, "{:?}", s3.body);
    assert!(s3.body["title"].as_str().unwrap().contains("Unsaved edits"));

    // Refusals still write nothing.
    assert_eq!(send(&repo, "POST", "/api/esign/test/sign", Some(json!({"template_id": tid, "values": {"fields": {"hours": 1}}, "signature": typed_sig("Ada"), "consent": false})), &[]).await.status, StatusCode::BAD_REQUEST);
    let missing = send(&repo, "POST", "/api/esign/test/sign", Some(json!({"template_id": tid, "values": {"fields": {}}, "signature": typed_sig("Ada Lovelace"), "consent": true})), &[]).await;
    assert_eq!(missing.status, StatusCode::UNPROCESSABLE_ENTITY);

    // Inbox stays empty; no documents, drafts, audit rows, mail, etc. from the sandbox itself.
    // (Saving the draft above wrote one audit row and the draft row; snapshot was taken after that.)
    assert_eq!(counts(&repo).await, before, "sandbox must not write e-sign records");
    assert_eq!(send(&repo, "GET", "/api/esign/documents", None, &[]).await.body["documents"].as_array().unwrap().len(), 0);

    // Layout: anonymous entry that would seal, and an outsider entry that would email.
    let (layout_id, rev) = publish_bound_layout(&repo, "requisition", json!({"mode": "entry", "identity": "anonymous", "signature_required": false})).await;
    let after_layout = counts(&repo).await;
    let vals = layout_req_values();
    let e = entry(&layout_id, rev, "test-display", "2026-12-06T15:00:00Z", vals);
    let sealed = send(&repo, "POST", "/api/esign/test/layout", Some(entry_json(e)), &[]).await;
    assert_eq!(sealed.status, StatusCode::OK, "{:?}", sealed.body);
    assert_eq!(sealed.body["test"], json!(true));
    assert_eq!(sealed.body["status"], json!("saved"));
    assert!(sealed.body["pdf_url"].as_str().unwrap().starts_with("/api/esign/preview/"));
    let pdfs = send(&repo, "GET", sealed.body["pdf_url"].as_str().unwrap(), None, &[]).await;
    let pt = String::from_utf8_lossy(&pdfs.bytes);
    assert!(pt.contains("TEST") && pt.contains("NOT VALID"));
    assert_eq!(counts(&repo).await, after_layout);

    let (ext_id, ext_rev) = publish_bound_layout(&repo, "requisition", json!({"mode": "entry", "identity": "external", "signature_required": false})).await;
    let after_ext_layout = counts(&repo).await;
    let mut ev = layout_req_values();
    ev["$name"] = json!("Eve Visitor"); ev["$email"] = json!("eve@outside.example");
    let pending = send(&repo, "POST", "/api/esign/test/layout", Some(entry_json(entry(&ext_id, ext_rev, "lobby", "2026-12-06T15:00:00Z", ev))), &[]).await;
    assert_eq!(pending.status, StatusCode::OK, "{:?}", pending.body);
    assert_eq!(pending.body["pending_confirmation"], json!(true));
    assert!(pending.body.get("document_id").is_none());
    assert_eq!(counts(&repo).await, after_ext_layout);

    // Wrong PIN on a PIN-bound layout: refused, and the person is not locked out.
    let (pin_id, pin_rev) = publish_bound_layout(&repo, "requisition", json!({"mode": "entry", "identity": "pin", "signature_required": true})).await;
    let after_pin_layout = counts(&repo).await;
    let mut pv = layout_req_values();
    pv["$code"] = json!("E100"); pv["$pin"] = json!("0000");
    let badpin = send(&repo, "POST", "/api/esign/test/layout", Some(entry_json(entry(&pin_id, pin_rev, "kiosk", "2026-12-06T15:00:00Z", pv))), &[]).await;
    assert_eq!(badpin.status, StatusCode::UNPROCESSABLE_ENTITY, "{:?}", badpin.body);
    assert_eq!(counts(&repo).await, after_pin_layout, "a wrong PIN in a test must not count as a failed attempt");
    // The same person can still sign in on the kiosk.
    let okpin = send(&repo, "POST", "/api/esign/kiosk/identify", Some(json!({"code": "E100", "pin": "4821"})), &[("x-esign-kiosk", key.as_str())]).await;
    assert_eq!(okpin.status, StatusCode::OK, "{:?}", okpin.body);

    assert_eq!(send(&repo, "GET", "/api/esign/documents", None, &[]).await.body["documents"].as_array().unwrap().len(), 0);
    assert_eq!(send(&repo, "GET", "/api/esign/drafts?status=open", None, &[]).await.body["drafts"].as_array().unwrap().len(), 0);
    assert_eq!(send(&repo, "GET", "/api/esign/pending", None, &[]).await.body["pending"].as_array().unwrap().len(), 0);
    let _ = (after_layout, after_ext_layout, ada);
}

#[tokio::test]
async fn test_form_layout_pin_validates_without_storing() {
    let repo = test_repo().await;
    let (_key, _) = setup(&repo).await;
    let (layout_id, rev) = publish_bound_layout(&repo, "requisition", json!({"mode": "entry", "identity": "pin", "signature_required": true})).await;
    let before = counts(&repo).await;
    let mut vals = layout_req_values();
    vals["$code"] = json!("E100"); vals["$pin"] = json!("4821");
    let r = send(&repo, "POST", "/api/esign/test/layout", Some(entry_json(entry(&layout_id, rev, "wall", "2026-12-06T15:00:00Z", vals))), &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["status"], json!("draft"));
    assert_eq!(r.body["signature_required"], json!(true));
    assert_eq!(r.body["signer"]["code"], json!("E100"));
    assert_eq!(counts(&repo).await, before);
}
