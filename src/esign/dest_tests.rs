//! Destinations: one layout, several places for the data. Covers the fan-out,
//! independence of failures, idempotency, retries, migration and test mode.

use super::tests::*;
use super::*;
use crate::destinations::{self, TEST_ENDPOINTS, TEST_SA_PATH};
use crate::interactive_data::{self as idata, FieldInput, LayoutBinding, NewTable, SubmitOutcome};
use serde_json::{json, Map, Value};
use std::sync::{atomic::{AtomicUsize, Ordering}, Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// A throwaway key made for these tests; it signs nothing real.
const TEST_KEY: &str = "-----BEGIN PRIVATE KEY-----\nMIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQDvJwSdPs8WtZgP\nA0itGYfDzx5ca/JGlWNrgPiJlvoW1dRhBBitGxfOQiN60b0G6ha/n4wFRxXctaNv\nLhXoYj5abUqKjVgvC73/3Lep6qd41fFuIQ7s+U0PeTkU8dkgmkLs3vkB1Cow5bCI\nLlIYgYsk/EfejY3ssm9k1dYIXi3olmBswv+bvyzUnLejL1YTpzhJbf0WzwGt/kW1\nWqs7QVgG5imVZlU16AEBFvZKkutaTfIkfJSbtaszMeUCg+2jOxnqGURxakDiefLU\nM+KuhSeMGlNz3H7thlQVHlhbDpi62UngrphJXZZQF/9mFeIKVILp8xMRqkeWXyP6\npIHiCGHpAgMBAAECggEAAiEdSHpw6b7s7bN92/DnRxVSy/TRmJkkREzzplz4sqFn\nHx4dvqFujM5E5nQHRfa2Xf2RWt6TL+64ywjOFns7QSVqBYULHC/tDYhiC1vwCQwS\nad4jopt4v4Elr31hekNcjzzQGuwwNa5/ElCJ3lcKVz/wTC4QOna49daO4O6Lij+g\nT/YCriZURt1HNDVo3SxWBZqxs3IRTzCz01FctgYUWCVVETdkvrWtPX8ehbP5RTBw\n+nJDjojVUS0LhEUtf5WhSe8xOm+lgCPuHkKDmWsGew2hdP2841XFwg8lhRFsPoiv\neWpelI8o24SVAen8V0bFswkP7K1xeAVewp86excbEQKBgQD7nu0qStk52+YJ+tl9\nkAexvJciZYGrotLUZ0CioztlsfT1Ssrmomsiz34g0BoFgOPclTuH+K4Q+eG3J1Fq\nxlGESzHeO6emqJ81elDmtmP9VVLdC+V/G328uaiyG/ynjAniSEXbQzz/YXOorIOD\nIhOwDwozfCgYhf5aiNiZlcub+QKBgQDzUIoxJ/ZP+0RUq6F1gRFRpUeOrdmcyFwI\nvWtpw5SkG/ET79rJwA/9imCdk5y9z6BB8Nlm7LdF/KfkXXnAANHRY5kjZ0p9Genk\nuBM9GqJuptJLU2yjat2W5MkifpO4DziERppWMu9veAeNtVSIL07XFdh+erpwfeWJ\n6U6Q3XURcQKBgQCu4iDYmjksu6fBG/Z6DNcsM3Wf1Ikxr/N06WbFI0qvPeaRbjBj\n6FMqWKjDSaAsXw8AS0CbGr5w0hyNXeh6m+ggWNsKKNA3R0+Qrbj5AZ+xfdIgDJqv\no33a4/daA5WxJeXgvna/FJaasTLf8zdctxyT64AdlJeRo9/LMP3KkZB4kQKBgH48\noRYT17VzdeZADcr7JdMoX1HlXOv8/9MBA8Oh13K1lIR1gxv9a85thub6eO351Pmh\nTgoacpP7G9hdrxcw1as/c2ps4ra5RSKHZmPjd7bVEnJGXC0E+uaY2MnuxhFOxFHM\nl7J1Rsici763/52QfeUVzncAkc5fY0IEK+D5JQ3hAoGBAKRTNhxwHL7gVDrZWuRc\nQ0eAVThl6hGKqn4zH+LpBrxtO6Hjkzn1JRfwa8ZYqswRxzjqiEBtwW+CSnvZ1voq\nWuQ2t92OkOdQktonRG+iFc0yJl8wSMAbdPK11y2A22TM1fQo2otdH+Wok5U0YA7i\n5EPf7k1KQREfr+LDR4eEE4w4\n-----END PRIVATE KEY-----";

fn write_sa() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("google-sa-{}.json", Uuid::new_v4()));
    std::fs::write(&path, json!({"type": "service_account", "client_email": "kiosk@example-project.iam.gserviceaccount.com", "private_key": TEST_KEY}).to_string()).unwrap();
    path
}

#[derive(Clone, Debug)]
#[allow(dead_code)] // `method` is kept for debugging failed assertions (Debug output).
struct Hit { method: String, path: String, auth: String, body: String, ok: bool }

struct Mock { hits: Arc<Mutex<Vec<Hit>>>, fail: Arc<AtomicUsize> }

impl Mock {
    fn appends(&self) -> Vec<Hit> { self.hits.lock().unwrap().iter().filter(|h| h.path.contains(":append") && h.ok).cloned().collect() }
}

/// A tiny Google: a token endpoint and the Sheets calls we use.
async fn start_mock() -> Mock {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mock = Mock { hits: Arc::new(Mutex::new(vec![])), fail: Arc::new(AtomicUsize::new(0)) };
    let (hits, fail) = (mock.hits.clone(), mock.fail.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            let (hits, fail) = (hits.clone(), fail.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head_end, len) = loop {
                    let n = s.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 { return; }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                        let len = head.lines().find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                        break (i + 4, len);
                    }
                };
                while buf.len() < head_end + len {
                    let n = s.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 { break; }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
                let mut first = head.lines().next().unwrap_or("").split(' ');
                let (method, path) = (first.next().unwrap_or("").to_string(), first.next().unwrap_or("").to_string());
                let auth = head.lines().find_map(|l| l.to_lowercase().starts_with("authorization:").then(|| l[14..].trim().to_string())).unwrap_or_default();
                let mut ok = true;
                let (status, reply) = if path.starts_with("/token") {
                    ("200 OK", json!({"access_token": "mock-token", "expires_in": 3600}))
                } else if path.contains(":append") {
                    if fail.load(Ordering::SeqCst) > 0 {
                        fail.fetch_sub(1, Ordering::SeqCst);
                        ok = false;
                        ("500 Internal Server Error", json!({"error": {"message": "backend busy"}}))
                    } else {
                        ("200 OK", json!({"updates": {"updatedRange": "Kiosk!A2:F2"}}))
                    }
                } else {
                    ("200 OK", json!({"properties": {"title": "Kiosk log"}, "sheets": [{"properties": {"title": "Kiosk"}}]}))
                };
                hits.lock().unwrap().push(Hit { method, path, auth, body, ok });
                let payload = reply.to_string();
                let _ = s.write_all(format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}", payload.len()).as_bytes()).await;
                let _ = s.shutdown().await;
            });
        }
    });
    TEST_ENDPOINTS.with(|c| *c.borrow_mut() = Some((format!("http://127.0.0.1:{port}/token"), format!("http://127.0.0.1:{port}"))));
    mock
}

const SHEET: &str = "1AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";

struct Fx { repo: ClientRepository, layout_id: String, rev: i64, table_id: String, w: Map<String, Value>, binding: LayoutBinding }

fn textbox(id: &str, label: &str, dest: Value) -> Value {
    json!({"id": id, "widget_type": "textbox", "x": 5.0, "y": 10.0, "w": 40.0, "h": 8.0, "z": 2, "props": {"label": label, "placeholder": "", "value": "", "dest_fields": dest}})
}

/// A layout with five boxes that can feed a table, the requisition form and a sheet.
async fn fixture(dests: &[&str], google_columns: bool) -> Fx {
    let repo = test_repo().await;
    ensure_templates(&repo).await.unwrap();
    let (table, fields) = idata::create_table(&repo, NewTable {
        name: "Front desk log", description: None, source: "test", template_id: None, pii_level: None, slug: None, id: None,
        fields: vec![
            FieldInput { label: Some("Name".into()), field_type: Some("text".into()), required: Some(true), ..Default::default() },
            FieldInput { label: Some("Department".into()), field_type: Some("text".into()), ..Default::default() },
        ],
    }, None).await.unwrap();
    let t = load_template(&repo, "requisition").await.unwrap().unwrap();
    let esign: layout::EsignBinding = serde_json::from_value(json!({"template_id": t.id, "mode": "entry", "section": "items", "identity": "anonymous", "signature_required": false})).unwrap();
    let esign = esign.clean(&repo).await.unwrap();
    let layout_id = Uuid::new_v4().to_string();
    let mut w = Map::new();
    for k in ["name", "dept", "item", "qty", "price"] { w.insert(k.into(), json!(Uuid::new_v4().to_string())); }
    let id = |k: &str| w[k].as_str().unwrap().to_string();
    let widgets = vec![
        textbox(&id("name"), "Your name", json!({"data": fields[0].id})),
        textbox(&id("dept"), "Department", json!({"data": fields[1].id, "esign": "f.department"})),
        textbox(&id("item"), "Item", json!({"esign": "r.description"})),
        textbox(&id("qty"), "How many", json!({"esign": "r.qty"})),
        textbox(&id("price"), "Unit price", json!({"esign": "r.unit_price"})),
        json!({"id": "btn", "widget_type": "button", "x": 40.0, "y": 80.0, "w": 20.0, "h": 8.0, "z": 3, "props": {"label": "Submit", "action": "submit_page"}}),
    ];
    let l: crate::models::Layout = serde_json::from_value(json!({"id": layout_id, "name": "Multi", "widgets": widgets, "interactive": true, "canvas_orientation": "landscape",
        "page_type": "single", "timing_mode": "global", "duration": 15, "shuffle": false, "items": [], "created_at": "2026-12-06T10:00:00Z", "updated_at": "2026-12-06T10:00:00Z"})).unwrap();
    repo.save_layout(&l).await.unwrap();
    let google = if dests.contains(&"google") {
        let cols = if google_columns { vec![json!({"widget_id": id("name"), "header": "Name"}), json!({"widget_id": id("dept"), "header": "Department"}), json!({"widget_id": id("qty"), "header": "Qty"})] } else { vec![] };
        Some(serde_json::from_value::<destinations::GoogleBinding>(json!({"spreadsheet": format!("https://docs.google.com/spreadsheets/d/{SHEET}/edit#gid=0"), "sheet": "Kiosk", "columns": cols})).unwrap().clean().unwrap())
    } else { None };
    let binding = LayoutBinding {
        table_id: dests.contains(&"data").then(|| table.id.clone()), esign: dests.contains(&"esign").then(|| esign.clone()), google,
        destinations: Some(dests.iter().map(|d| d.to_string()).collect()), multi: dests.len() > 1, ..Default::default()
    };
    idata::set_binding(&repo, &layout_id, &binding).await.unwrap();
    let mut l = l;
    idata::sync_layout_bindings(&repo, &l).await.unwrap();
    let warnings = idata::attach_data_capture(&repo, &mut l).await.unwrap();
    let _ = warnings;
    let rev = repo.publish_layout_revision(&l, Some("tester")).await.unwrap().revision;
    Fx { repo, layout_id, rev, table_id: table.id, w, binding }
}

fn payload(fx: &Fx, id: &str, name: &str) -> idata::SubmitPayload {
    let wid = |k: &str| fx.w[k].clone();
    let mut p = entry(&fx.layout_id, fx.rev, "lobby-1", "2026-12-08T14:00:00Z", json!({}));
    p.id = id.to_string();
    p.widget_values = [("name", json!(name)), ("dept", json!("Front desk")), ("item", json!("Printer paper")), ("qty", json!(3)), ("price", json!(12.49))]
        .into_iter().map(|(k, v)| (wid(k).as_str().unwrap().to_string(), v)).collect();
    p
}

async fn count(repo: &ClientRepository, sql: &str) -> i64 { idata::q(repo, sql, &[]).await.unwrap()[0][0].int().unwrap() }
async fn documents(repo: &ClientRepository) -> usize { send(repo, "GET", "/api/esign/documents", None, &[]).await.body["documents"].as_array().unwrap().len() }
async fn statuses(repo: &ClientRepository) -> Vec<(String, String, i64)> {
    let mut v: Vec<(String, String, i64)> = idata::q(repo, "SELECT destination, status, attempts FROM layout_deliveries ORDER BY destination", &[]).await.unwrap()
        .iter().map(|r| (r[0].s(), r[1].s(), r[2].int().unwrap())).collect();
    v.sort();
    v
}
async fn make_due(repo: &ClientRepository) { idata::x(repo, "UPDATE layout_deliveries SET next_attempt_at = '2000-01-01T00:00:00.000Z' WHERE status = 'pending'", &[]).await.unwrap(); }

#[test]
fn destination_order_is_fixed_and_links_become_ids() {
    let list: Vec<String> = ["google", "bogus", "esign", "data", "esign"].iter().map(|s| s.to_string()).collect();
    assert_eq!(destinations::order(&list), vec!["data", "esign", "google"]);
    assert_eq!(destinations::spreadsheet_id(&format!("https://docs.google.com/spreadsheets/d/{SHEET}/edit?usp=sharing")).unwrap(), SHEET);
    assert_eq!(destinations::spreadsheet_id(SHEET).unwrap(), SHEET);
    assert_eq!(destinations::spreadsheet_id("").unwrap(), "");
    assert!(destinations::spreadsheet_id("https://example.com/not-a-sheet").is_err());
    let g: destinations::GoogleBinding = serde_json::from_value(json!({"spreadsheet": SHEET, "sheet": "  ", "columns": [{"widget_id": "a", "header": ""}, {"widget_id": "a", "header": "dup"}]})).unwrap();
    let g = g.clean().unwrap();
    assert_eq!(g.sheet, "Sheet1");
    assert_eq!(g.columns.len(), 1, "a widget is one column");
    assert_eq!(g.columns[0].header, "Column 1");
    assert!(serde_json::from_value::<destinations::GoogleBinding>(json!({"sheet": "a/b"})).unwrap().clean().is_err());
}

#[tokio::test]
async fn fan_out_writes_each_destination_once_and_a_replay_adds_nothing() {
    let mock = start_mock().await;
    TEST_SA_PATH.with(|c| *c.borrow_mut() = Some(write_sa()));
    let fx = fixture(&["data", "esign", "google"], true).await;
    let (repo, p) = (&fx.repo, payload(&fx, &Uuid::new_v4().to_string(), "Ada"));
    let (saved, v) = submit_entry(repo, &p).await.expect("fan-out");
    assert!(saved);
    let status: Vec<(String, String)> = v["deliveries"].as_array().unwrap().iter().map(|d| (d["destination"].as_str().unwrap().into(), d["status"].as_str().unwrap().into())).collect();
    assert_eq!(status, vec![("data".to_string(), "delivered".to_string()), ("esign".into(), "delivered".into()), ("google".into(), "delivered".into())], "{v:?}");
    assert!(v["document_id"].is_string(), "the e-sign result is passed on to the player");
    assert_eq!(count(repo, "SELECT COUNT(*) FROM data_records").await, 1);
    assert_eq!(documents(repo).await, 1);
    let appends = mock.appends();
    assert_eq!(appends.len(), 1);
    assert_eq!(appends[0].auth, "Bearer mock-token");
    assert!(appends[0].path.contains(SHEET) && appends[0].path.contains("valueInputOption=RAW"), "{}", appends[0].path);
    let body: Value = serde_json::from_str(&appends[0].body).unwrap();
    let row = body["values"][0].as_array().unwrap();
    assert_eq!(&row[..3], &[json!("Ada"), json!("Front desk"), json!("3")], "columns follow the mapping");
    assert_eq!(row.len(), 6, "received at, display and record id follow");
    assert_eq!(row[5], json!(p.id));
    let token_call = mock.hits.lock().unwrap().iter().find(|h| h.path == "/token").cloned().unwrap();
    assert!(token_call.body.contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer") && token_call.body.matches('.').count() >= 2, "a signed JWT is sent");
    assert_eq!(statuses(repo).await.iter().map(|s| s.1.as_str()).collect::<Vec<_>>(), ["delivered", "delivered", "delivered"]);
    let kept = idata::q(repo, "SELECT payload_json FROM layout_deliveries", &[]).await.unwrap();
    assert!(kept.iter().all(|r| r[0].s() == "{}"), "what was typed is not kept once delivered");

    // The same entry again (the player's spool resends after a lost reply).
    let (saved, again) = submit_entry(repo, &p).await.expect("replay");
    assert!(!saved, "{again:?}");
    assert_eq!(count(repo, "SELECT COUNT(*) FROM data_records").await, 1);
    assert_eq!(documents(repo).await, 1);
    assert_eq!(mock.appends().len(), 1, "no second row in the sheet");
    assert_eq!(count(repo, "SELECT COUNT(*) FROM layout_deliveries").await, 3);
}

#[tokio::test]
async fn one_destination_failing_does_not_lose_or_repeat_the_others() {
    let mock = start_mock().await;
    TEST_SA_PATH.with(|c| *c.borrow_mut() = Some(write_sa()));
    mock.fail.store(2, Ordering::SeqCst);
    let fx = fixture(&["data", "esign", "google"], true).await;
    let repo = &fx.repo;
    let p = payload(&fx, &Uuid::new_v4().to_string(), "Grace");
    let (saved, v) = submit_entry(repo, &p).await.expect("the kiosk still gets a thank-you");
    assert!(saved);
    assert_eq!(v["deliveries"][2]["status"], json!("queued"), "{v:?}");
    assert_eq!(count(repo, "SELECT COUNT(*) FROM data_records").await, 1, "the table has it");
    assert_eq!(documents(repo).await, 1, "the form has it");
    assert_eq!(statuses(repo).await, vec![("data".to_string(), "delivered".to_string(), 1), ("esign".into(), "delivered".into(), 1), ("google".into(), "pending".into(), 1)]);
    // The player resends while Google is still down: nothing is written twice.
    let (_, replay) = submit_entry(repo, &p).await.expect("replay");
    assert_eq!(replay["deliveries"][2]["status"], json!("queued"));
    assert_eq!(count(repo, "SELECT COUNT(*) FROM data_records").await, 1);
    assert_eq!(documents(repo).await, 1);
    assert_eq!(mock.appends().len(), 0, "still waiting for its time");
    // Not yet due: the worker leaves it alone.
    assert_eq!(destinations::run_due(repo, 10).await, 0);
    make_due(repo).await;
    assert_eq!(destinations::run_due(repo, 10).await, 1);
    let s = statuses(repo).await;
    assert_eq!(s[2].1, "pending", "second failure: waits again");
    assert_eq!(s[2].2, 2);
    make_due(repo).await;
    assert_eq!(destinations::run_due(repo, 10).await, 1);
    assert_eq!(statuses(repo).await[2], ("google".to_string(), "delivered".to_string(), 3));
    assert_eq!(mock.appends().len(), 1, "exactly one row after the retries");
    make_due(repo).await;
    assert_eq!(destinations::run_due(repo, 10).await, 0, "delivered rows are never sent again");
    // Admin view and manual retry.
    let list = idata::q(repo, "SELECT id FROM layout_deliveries WHERE destination = 'google'", &[]).await.unwrap();
    let id = list[0][0].s();
    assert!(destinations::retry_handler(axum::extract::State(repo.clone()), Extension(crate::middleware::AuthenticatedPrincipal { username: "admin".into(), role: "admin".into() }), axum::extract::Path(id)).await.is_err(), "already delivered");
    let d = destinations::deliveries_handler(axum::extract::State(repo.clone()), axum::extract::Path(fx.layout_id.clone())).await.unwrap();
    assert_eq!(d.0["summary"]["google"]["delivered"], json!(1));
    assert!(d.0["items"].as_array().unwrap().iter().all(|i| i.get("payload_json").is_none()), "the admin list never shows entries");
}

#[tokio::test]
async fn a_manual_retry_sends_a_failed_row() {
    let mock = start_mock().await;
    TEST_SA_PATH.with(|c| *c.borrow_mut() = Some(write_sa()));
    let fx = fixture(&["data", "google"], true).await;
    let repo = &fx.repo;
    mock.fail.store(1000, Ordering::SeqCst);
    let p = payload(&fx, &Uuid::new_v4().to_string(), "Ada");
    submit_entry(repo, &p).await.expect("saved");
    for _ in 0..14 { make_due(repo).await; destinations::run_due(repo, 10).await; }
    let s = statuses(repo).await;
    assert_eq!(s[1].1, "failed", "gives up after many tries: {s:?}");
    assert_eq!(s[0].1, "delivered");
    mock.fail.store(0, Ordering::SeqCst);
    let id = idata::q(repo, "SELECT id FROM layout_deliveries WHERE destination = 'google'", &[]).await.unwrap()[0][0].s();
    let r = destinations::retry_handler(axum::extract::State(repo.clone()), Extension(crate::middleware::AuthenticatedPrincipal { username: "admin".into(), role: "admin".into() }), axum::extract::Path(id)).await.unwrap();
    assert_eq!(r.0["status"], json!("delivered"), "{:?}", r.0);
    assert_eq!(mock.appends().len(), 1);
}

#[tokio::test]
async fn google_that_is_not_connected_keeps_entries_until_it_is() {
    let mock = start_mock().await;
    let fx = fixture(&["google"], true).await;
    let repo = &fx.repo;
    assert!(!destinations::google_status(repo).await.configured);
    let p = payload(&fx, &Uuid::new_v4().to_string(), "Ada");
    let (saved, v) = submit_entry(repo, &p).await.expect("saved for later");
    assert!(saved);
    assert_eq!(v["deliveries"][0]["status"], json!("queued"));
    let rows = idata::q(repo, "SELECT status, attempts, last_error FROM layout_deliveries", &[]).await.unwrap();
    assert_eq!(rows[0][0].s(), "pending");
    assert_eq!(rows[0][1].int(), Some(0), "a missing connection is not a failed try");
    assert!(rows[0][2].s().contains("not connected"), "{:?}", rows[0][2]);
    TEST_SA_PATH.with(|c| *c.borrow_mut() = Some(write_sa()));
    make_due(repo).await;
    assert_eq!(destinations::run_due(repo, 10).await, 1);
    assert_eq!(statuses(repo).await[0].1, "delivered");
    assert_eq!(mock.appends().len(), 1);
    let ck = destinations::google_check(SHEET, "Kiosk").await.unwrap();
    assert_eq!(ck["tab_found"], json!(true));
    assert_eq!(ck["title"], json!("Kiosk log"));
}

#[tokio::test]
async fn what_the_person_can_fix_is_refused_before_anything_is_written() {
    let mock = start_mock().await;
    TEST_SA_PATH.with(|c| *c.borrow_mut() = Some(write_sa()));
    let fx = fixture(&["data", "esign", "google"], true).await;
    let repo = &fx.repo;
    let mut p = payload(&fx, &Uuid::new_v4().to_string(), "");
    p.widget_values.insert(fx.w["name"].as_str().unwrap().to_string(), json!(""));
    let (code, body) = submit_entry(repo, &p).await.unwrap_err();
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["errors"][0]["key"], json!(format!("w:{}", fx.w["name"].as_str().unwrap())), "errors point at the widget: {body:?}");
    assert_eq!(count(repo, "SELECT COUNT(*) FROM data_records").await, 0);
    assert_eq!(documents(repo).await, 0);
    assert_eq!(count(repo, "SELECT COUNT(*) FROM layout_deliveries").await, 0);
    assert!(mock.appends().is_empty());
    // The e-sign form's own check (a required form field) also stops everything.
    let mut q = payload(&fx, &Uuid::new_v4().to_string(), "Ada");
    q.widget_values.insert(fx.w["dept"].as_str().unwrap().to_string(), json!(""));
    let (code, body) = submit_entry(repo, &q).await.unwrap_err();
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    assert_eq!(body["errors"][0]["key"], json!(format!("w:{}", fx.w["dept"].as_str().unwrap())), "{body:?}");
    assert_eq!(count(repo, "SELECT COUNT(*) FROM data_records").await, 0, "the table is not written when the form refuses");
    assert_eq!(count(repo, "SELECT COUNT(*) FROM layout_deliveries").await, 0);
    assert!(mock.appends().is_empty());
}

#[tokio::test]
async fn a_second_destination_that_breaks_after_the_first_succeeded_is_recorded() {
    let _mock = start_mock().await;
    let fx = fixture(&["data", "esign"], false).await;
    let repo = &fx.repo;
    // The table is archived after publishing: the form still accepts the entry.
    idata::x(repo, "UPDATE data_tables SET archived_at = '2026-12-07T00:00:00Z' WHERE id = ?1", &[idata::DVal::t(&fx.table_id)]).await.unwrap();
    let p = payload(&fx, &Uuid::new_v4().to_string(), "Ada");
    let (saved, v) = submit_entry(repo, &p).await.expect("the form took it, so the kiosk says thanks");
    assert!(saved);
    assert_eq!(v["deliveries"][0]["status"], json!("failed"), "{v:?}");
    assert!(v["deliveries"][0]["error"].as_str().unwrap().contains("not available"));
    assert_eq!(v["deliveries"][1]["status"], json!("delivered"));
    assert_eq!(documents(repo).await, 1);
    assert_eq!(count(repo, "SELECT COUNT(*) FROM data_records").await, 0);
    // Restored: Retry delivers it, and the form is not touched again.
    idata::x(repo, "UPDATE data_tables SET archived_at = NULL WHERE id = ?1", &[idata::DVal::t(&fx.table_id)]).await.unwrap();
    let id = idata::q(repo, "SELECT id FROM layout_deliveries WHERE destination = 'data'", &[]).await.unwrap()[0][0].s();
    let r = destinations::retry_handler(axum::extract::State(repo.clone()), Extension(crate::middleware::AuthenticatedPrincipal { username: "admin".into(), role: "admin".into() }), axum::extract::Path(id)).await.unwrap();
    assert_eq!(r.0["status"], json!("delivered"), "{:?}", r.0);
    assert_eq!(count(repo, "SELECT COUNT(*) FROM data_records").await, 1);
    assert_eq!(documents(repo).await, 1);
}

#[tokio::test]
async fn publishing_keeps_the_old_shape_for_one_destination_and_lists_several() {
    let _mock = start_mock().await;
    let table_only = fixture(&["data"], false).await;
    let cap = idata::revision_snapshot(&table_only.repo, &table_only.layout_id, Some(table_only.rev)).await.unwrap().unwrap().1["data_capture"].clone();
    assert!(cap.get("destinations").is_none() && cap.get("kind").is_none(), "unchanged for a single table: {cap:?}");
    assert_eq!(cap["table_id"], json!(table_only.table_id));
    let form_only = fixture(&["esign"], false).await;
    let cap = idata::revision_snapshot(&form_only.repo, &form_only.layout_id, Some(form_only.rev)).await.unwrap().unwrap().1["data_capture"].clone();
    assert_eq!(cap["kind"], json!("esign"));
    assert!(cap.get("destinations").is_none());
    let all = fixture(&["google", "esign", "data"], true).await;
    let cap = idata::revision_snapshot(&all.repo, &all.layout_id, Some(all.rev)).await.unwrap().unwrap().1["data_capture"].clone();
    let ids: Vec<&str> = cap["destinations"].as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["data", "esign", "google"]);
    assert!(cap["destinations"][2]["spreadsheet"] == json!(SHEET));
    // The form can no longer be chosen once the add-on is off.
    crate::esign::gate::force_for_test(Some(false));
    let r = idata::put_binding_handler(axum::extract::State(all.repo.clone()), Extension(crate::middleware::AuthenticatedPrincipal { username: "admin".into(), role: "admin".into() }), axum::extract::Path(all.layout_id.clone()), axum::Json(all.binding.clone())).await;
    crate::esign::gate::force_for_test(None);
    assert!(r.is_err());
}

#[tokio::test]
async fn old_bindings_move_to_the_matching_destination() {
    let repo = test_repo().await;
    ensure_templates(&repo).await.unwrap();
    let t = load_template(&repo, "requisition").await.unwrap().unwrap();
    let eb: layout::EsignBinding = serde_json::from_value(json!({"template_id": t.id})).unwrap();
    // 1. A form binding becomes "E-signature form".
    idata::set_binding(&repo, "l1", &LayoutBinding { esign: Some(eb.clone()), ..Default::default() }).await.unwrap();
    let b = idata::get_binding(&repo, "l1").await.unwrap().unwrap();
    assert_eq!(b.effective_destinations(), vec!["esign"]);
    assert!(!b.multi);
    // 2. A table binding stays "Data collection".
    idata::set_binding(&repo, "l2", &LayoutBinding { table_id: Some("t".into()), ..Default::default() }).await.unwrap();
    assert_eq!(idata::get_binding(&repo, "l2").await.unwrap().unwrap().effective_destinations(), vec!["data"]);
    // 3. Nothing saved yet: data collection is the default.
    assert!(idata::get_binding(&repo, "l3").await.unwrap().is_none());
    assert_eq!(LayoutBinding::default().effective_destinations(), vec!["data"]);
    // 4. A form binding on a layout that had written data records keeps both.
    let (table, _) = idata::create_table(&repo, NewTable { name: "Old", description: None, source: "test", template_id: None, pii_level: None, slug: None, id: None,
        fields: vec![FieldInput { label: Some("Name".into()), field_type: Some("text".into()), ..Default::default() }] }, None).await.unwrap();
    idata::x(&repo, "INSERT INTO data_records (id, table_id, schema_version, layout_id, layout_revision, values_json, extras_json, client_id, client_address, session_id, consent_version, collected_at, received_at, source, verified, legacy_ids, deleted_at) VALUES ('r1', ?1, 1, 'l4', 1, '{}', NULL, 'c', NULL, NULL, NULL, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z', 'player', 1, NULL, NULL)", &[idata::DVal::t(&table.id)]).await.unwrap();
    idata::set_binding(&repo, "l4", &LayoutBinding { esign: Some(eb), ..Default::default() }).await.unwrap();
    let b = idata::get_binding(&repo, "l4").await.unwrap().unwrap();
    assert_eq!(b.effective_destinations(), vec!["data", "esign"]);
    assert!(b.multi);
    assert_eq!(b.table_id.as_deref(), Some(table.id.as_str()));
}

#[tokio::test]
async fn test_mode_describes_every_destination_and_writes_nothing() {
    let mock = start_mock().await;
    TEST_SA_PATH.with(|c| *c.borrow_mut() = Some(write_sa()));
    let fx = fixture(&["data", "esign", "google"], true).await;
    let repo = &fx.repo;
    let p = payload(&fx, &Uuid::new_v4().to_string(), "Ada");
    let v = destinations::test_submit(repo, &p).await.unwrap_or_else(|r| panic!("{:?}", r.status()));
    assert_eq!(v["test"], json!(true));
    let d: Vec<(&str, &str)> = v["deliveries"].as_array().unwrap().iter().map(|d| (d["destination"].as_str().unwrap(), d["status"].as_str().unwrap())).collect();
    assert!(d.contains(&("data", "would_save")) && d.contains(&("google", "would_send")) && d.iter().any(|(k, _)| *k == "esign"), "{d:?}");
    let g = v["deliveries"].as_array().unwrap().iter().find(|d| d["destination"] == json!("google")).unwrap();
    assert_eq!(g["headers"].as_array().unwrap()[..3], [json!("Name"), json!("Department"), json!("Qty")]);
    assert_eq!(g["row"][0], json!("Ada"));
    assert_eq!(count(repo, "SELECT COUNT(*) FROM data_records").await, 0);
    assert_eq!(count(repo, "SELECT COUNT(*) FROM layout_deliveries").await, 0);
    assert_eq!(documents(repo).await, 0);
    assert!(mock.hits.lock().unwrap().is_empty(), "nothing is sent to Google");
    // Mistakes show up the same way as for real.
    let mut bad = payload(&fx, &Uuid::new_v4().to_string(), "");
    bad.widget_values.insert(fx.w["name"].as_str().unwrap().to_string(), json!(""));
    let err = destinations::test_submit(repo, &bad).await.unwrap_err();
    assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn test_mode_of_a_single_form_layout_is_what_it_was() {
    let repo = test_repo().await;
    setup(&repo).await;
    let (layout_id, rev) = publish_bound_layout(&repo, "requisition", json!({"mode": "entry", "section": "items", "identity": "anonymous", "signature_required": false})).await;
    let p = entry(&layout_id, rev, "lobby-1", "2026-12-08T14:00:00Z", json!({"f.department": "Front desk", "r.description": "Printer paper", "r.qty": 3, "r.unit_price": 12.49}));
    let v = destinations::test_submit(&repo, &p).await.unwrap_or_else(|r| panic!("{:?}", r.status()));
    assert_eq!(v["status"], json!("saved"));
    assert!(v["pdf_url"].is_string(), "the watermarked PDF is still produced");
    assert_eq!(v["deliveries"][0]["destination"], json!("esign"));
    assert_eq!(documents(&repo).await, 0);
}

#[tokio::test]
async fn singles_keep_working_through_the_fan_out_free_path() {
    let _mock = start_mock().await;
    let fx = fixture(&["data"], false).await;
    let repo = &fx.repo;
    let mut p = entry(&fx.layout_id, fx.rev, "lobby-1", "2026-12-08T14:00:00Z", json!({"name": "Ada"}));
    p.id = Uuid::new_v4().to_string();
    let out = idata::submit_record(repo, p.clone(), true, None).await.ok().unwrap();
    assert!(matches!(out, SubmitOutcome::Saved(_)));
    assert!(matches!(idata::submit_record(repo, p, true, None).await.ok().unwrap(), SubmitOutcome::Duplicate(_)));
    assert_eq!(count(repo, "SELECT COUNT(*) FROM layout_deliveries").await, 0, "one table needs no delivery bookkeeping");
}

#[tokio::test]
async fn the_worker_reports_database_errors_instead_of_seeing_nothing_due() {
    let fx = fixture(&["data"], false).await;
    let repo = &fx.repo;
    assert_eq!(destinations::try_run_due(repo, 10).await, Ok(0));
    idata::x(repo, "ALTER TABLE layout_deliveries RENAME TO layout_deliveries_gone", &[]).await.unwrap();
    assert!(destinations::try_run_due(repo, 10).await.is_err(), "a broken query must not look like an empty queue");
    assert_eq!(destinations::run_due(repo, 10).await, 0, "run_due logs and carries on");
    assert_eq!(destinations::worker_delay_secs(0), 30);
    assert_eq!(destinations::worker_delay_secs(1), 60);
    assert_eq!(destinations::worker_delay_secs(9), 300, "backoff is capped");
}
