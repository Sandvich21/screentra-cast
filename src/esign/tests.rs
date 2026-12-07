//! E-sign add-on tests: evaluator, templates and calculations, links, the
//! PDF writer, the seal, and the HTTP flow on a scratch PostgreSQL database
//! (`crate::test_db`; run with `tools/test-postgres.sh`).

use super::expr::{self, Val};
use super::template::{self, Definition};
use super::*;
use axum::body::{to_bytes, Body};
use axum::http::Request;
use serde_json::{json, Value};
use tower::ServiceExt;

fn ev(src: &str) -> Val { expr::eval_str(src, &|_| None).unwrap() }
fn ev_with(src: &str, vars: &[(&str, Val)]) -> Result<Val, String> {
    expr::eval_str(src, &|n| vars.iter().find(|(k, _)| *k == n).map(|(_, v)| v.clone()))
}

// ── Evaluator ───────────────────────────────────────────────────────────────

#[test]
fn evaluator_arithmetic_precedence_and_functions() {
    assert_eq!(ev("1 + 2 * 3"), Val::Num(7.0));
    assert_eq!(ev("(1 + 2) * 3"), Val::Num(9.0));
    assert_eq!(ev("-2 * -3"), Val::Num(6.0));
    assert_eq!(ev("10 % 4"), Val::Num(2.0));
    assert_eq!(ev("ROUND(2.345, 2)"), Val::Num(2.35));
    assert_eq!(ev("ROUND(1.005, 2)"), Val::Num(1.01));
    assert_eq!(ev("ROUND(-2.5)"), Val::Num(-3.0));
    assert_eq!(ev("MAX(1, 5, 3)"), Val::Num(5.0));
    assert_eq!(ev("MIN(4, 2)"), Val::Num(2.0));
    assert_eq!(ev("IF(2 > 1 AND NOT FALSE, 'yes', 'no')"), Val::Str("yes".into()));
    assert_eq!(ev("IF(1 >= 2 || 1 == 1, 1, 0)"), Val::Num(1.0));
    assert_eq!(ev("COALESCE(NULL, '', 7)"), Val::Num(7.0));
    assert_eq!(ev("ABS(-3) + FLOOR(2.7) + CEIL(0.2)"), Val::Num(6.0));
    assert_eq!(ev("1 / 0"), Val::Null, "division by zero is empty, not an error");
    assert_eq!(ev("0.1 + 0.2").to_json(), json!(0.3), "float noise is cleaned");
}

#[test]
fn evaluator_time_and_date_differences() {
    assert_eq!(ev("HOURS('08:00', '16:30')"), Val::Num(8.5));
    assert_eq!(ev("HOURS('22:00', '06:00')"), Val::Num(8.0), "overnight shift");
    assert_eq!(ev("MINUTES('09:15', '09:45')"), Val::Num(30.0));
    assert_eq!(ev("HOURS('25:00', '06:00')"), Val::Null);
    assert_eq!(ev("HOURS('', '06:00')"), Val::Null);
    assert_eq!(ev("DAYS('2026-12-07', '2026-12-13')"), Val::Num(6.0));
    assert_eq!(ev("DAYS('2026-02-30', '2026-03-01')"), Val::Null);
}

#[test]
fn evaluator_reads_fields_and_lists_only() {
    let v = ev_with("SUM(items.line_total) + tax", &[("items.line_total", Val::List(vec![Val::Num(10.0), Val::Null, Val::Num(2.5)])), ("tax", Val::Num(1.0))]).unwrap();
    assert_eq!(v, Val::Num(13.5));
    assert_eq!(ev_with("COUNT(items.qty)", &[("items.qty", Val::List(vec![Val::Num(1.0), Val::Null, Val::Str(" ".into())]))]).unwrap(), Val::Num(1.0));
    assert_eq!(ev_with("qty * price", &[("qty", Val::Str("3".into())), ("price", Val::Null)]).unwrap(), Val::Num(0.0));
    assert!(ev_with("qty * 2", &[("qty", Val::Str("abc".into()))]).is_err());
    assert!(ev_with("items.qty * 2", &[("items.qty", Val::List(vec![]))]).is_err(), "lists need SUM()");
    assert!(ev_with("constructor", &[]).unwrap_err().contains("Unknown field"));
    assert!(ev_with("__proto__ + 1", &[]).is_err());
}

#[test]
fn evaluator_rejects_unsafe_or_malformed_input() {
    for bad in [
        "eval('1')", "require('fs')", "process.exit()", "a.b.c", "1 +", "(1", "1 2", "SUM()", "ROUND(1,2,3)", "IF(1,2)",
        "x = 1; y", "`1`", "'unterminated", "a[0]", "fetch('http://x')", "this", "a..b", "1..2", "",
    ] {
        let r = expr::parse(bad);
        let ok_but_unknown = r.as_ref().map(|e| expr::eval(e, &|_| None).is_err()).unwrap_or(true);
        assert!(r.is_err() || ok_but_unknown, "{bad:?} must not evaluate");
    }
    let deep = format!("{}1{}", "(".repeat(40), ")".repeat(40));
    assert!(expr::parse(&deep).is_err(), "nesting is bounded");
    let negs = format!("{}1", "-".repeat(40));
    assert!(expr::parse(&negs).is_err());
    assert!(expr::parse(&"1+".repeat(300)).is_err(), "length is bounded");
    assert_eq!(expr::refs(&expr::parse("SUM(items.qty) * rate + IF(rate > 1, rate, base)").unwrap()), vec!["items.qty", "rate", "base"]);
}

// ── Templates and calculations ──────────────────────────────────────────────

fn tpl(kind: &str) -> Definition { template::builtin().into_iter().find(|(k, _)| k == kind).unwrap().1 }

pub(super) fn timesheet_values() -> Value {
    json!({
        "fields": {"week_start": "2026-12-07", "department": "Maintenance"},
        "sections": {"entries": [
            {"date": "2026-12-07", "time_in": "07:00", "time_out": "15:30", "break_min": 30, "task": "WO-1001 boiler"},
            {"date": "2026-12-07", "time_in": "16:00", "time_out": "18:00", "break_min": 0, "task": "WO-1002"},
            {"date": "2026-12-08", "time_in": "22:00", "time_out": "06:30", "break_min": 30},
            {"date": "2026-12-09", "time_in": "07:00", "time_out": "19:00", "break_min": 60},
            {"date": "2026-12-10", "time_in": "07:00", "time_out": "19:00", "break_min": 60},
            {"date": "2026-12-11", "time_in": "07:00", "time_out": "19:00", "break_min": 60},
            {"date": "", "time_in": "", "time_out": "", "break_min": null, "task": ""}
        ]}
    })
}

#[test]
fn builtin_templates_validate() {
    for (_, def) in template::builtin() {
        def.validate().unwrap();
    }
}

#[test]
fn timesheet_daily_weekly_and_overtime_totals() {
    let c = template::compute(&tpl("timesheet"), &timesheet_values()).unwrap();
    let rows = c.data["sections"]["entries"].as_array().unwrap();
    assert_eq!(rows.len(), 6, "the blank spare row is dropped");
    assert_eq!(rows[0]["hours"], json!(8.0));
    assert_eq!(rows[2]["hours"], json!(8.0), "overnight shift minus break");
    assert_eq!(rows[3]["hours"], json!(11.0));
    assert_eq!(c.data["groups"]["daily"][0], json!({"group": "2026-12-07", "value": 10.0}));
    assert_eq!(c.data["groups"]["daily"].as_array().unwrap().len(), 5);
    assert_eq!(c.data["fields"]["total_hours"], json!(51.0));
    assert_eq!(c.data["fields"]["regular_hours"], json!(40.0));
    assert_eq!(c.data["fields"]["overtime_hours"], json!(11.0));
    assert!(c.mismatches.is_empty());
}

#[test]
fn timesheet_checks_and_required_fields() {
    let mut v = timesheet_values();
    v["sections"]["entries"][0]["date"] = json!("2026-12-20");
    v["sections"]["entries"][1]["time_out"] = json!("");
    v["sections"]["entries"][3]["break_min"] = json!(800);
    let errs = template::compute(&tpl("timesheet"), &v).unwrap_err();
    let msgs: Vec<String> = errs.iter().map(|e| format!("{}: {}", e.key, e.message)).collect();
    assert!(msgs.iter().any(|m| m.starts_with("entries.0:") && m.contains("within the week")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.starts_with("entries.1.time_out: Required")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.starts_with("entries.3.break_min:")), "{msgs:?}");
    let empty = template::compute(&tpl("timesheet"), &json!({"fields": {}, "sections": {}})).unwrap_err();
    assert!(empty.iter().any(|e| e.key == "week_start"));
    assert!(empty.iter().any(|e| e.key == "entries" && e.message.contains("at least 1")));
}

pub(super) fn requisition_values() -> Value {
    json!({
        "fields": {"department": "Maintenance", "tax_rate": 7},
        "sections": {"items": [
            {"description": "Ball valve 3/4\"", "link": "https://www.example.com/valve?id=12", "qty": 3, "unit_price": 12.49},
            {"description": "=HYPERLINK(\"http://evil\")", "qty": "2", "unit_price": "0.1"},
            {"description": "PEX crimp rings", "link": "http://supplier.example/rings", "qty": 1.5, "unit_price": 3.333}
        ]}
    })
}

#[test]
fn requisition_line_and_grand_totals() {
    let c = template::compute(&tpl("requisition"), &requisition_values()).unwrap();
    let items = c.data["sections"]["items"].as_array().unwrap();
    assert_eq!(items[0]["line_total"], json!(37.47));
    assert_eq!(items[1]["line_total"], json!(0.2));
    assert_eq!(items[2]["line_total"], json!(5.0));
    assert_eq!(items[0]["link"], json!("https://www.example.com/valve?id=12"));
    assert_eq!(c.data["fields"]["subtotal"], json!(42.67));
    assert_eq!(c.data["fields"]["tax"], json!(2.99));
    assert_eq!(c.data["fields"]["grand_total"], json!(45.66));
    assert_eq!(template::display(&c.data["fields"]["grand_total"], Some("currency")), "$45.66");
    assert_eq!(template::display(&json!(1234567.5), Some("currency")), "$1,234,567.50");
    assert_eq!(template::display(&json!(7.5), Some("hours")), "7.50");
}

#[test]
fn client_calculations_are_verified_by_the_server() {
    let mut v = requisition_values();
    v["sections"]["items"][0]["line_total"] = json!(37.47);
    v["fields"]["grand_total"] = json!(45.66);
    assert!(template::compute(&tpl("requisition"), &v).unwrap().mismatches.is_empty());
    v["fields"]["grand_total"] = json!(1.0);
    v["sections"]["items"][0]["line_total"] = json!(0.01);
    let c = template::compute(&tpl("requisition"), &v).unwrap();
    let keys: Vec<&str> = c.mismatches.iter().map(|m| m.key.as_str()).collect();
    assert_eq!(keys, vec!["items.0.line_total", "grand_total"]);
}

#[test]
fn links_must_be_plain_http_or_https() {
    assert_eq!(template::clean_link("https://example.com/item?a=1").unwrap(), "https://example.com/item?a=1");
    assert_eq!(template::clean_link(" HTTP://Example.COM ").unwrap(), "http://example.com/");
    for bad in ["javascript:alert(1)", "data:text/html,<b>x</b>", "file:///etc/passwd", "ftp://x.example/", "https://user:pw@example.com/", "example.com/item", "https://exa mple.com", "https://", "vbscript:msgbox", "https://example.com/\u{0007}"] {
        assert!(template::clean_link(bad).is_err(), "{bad:?} must be rejected");
    }
    assert!(template::clean_link(&format!("https://example.com/{}", "a".repeat(3000))).is_err());
    let mut v = requisition_values();
    v["sections"]["items"][0]["link"] = json!("javascript:alert(document.cookie)");
    let errs = template::compute(&tpl("requisition"), &v).unwrap_err();
    assert!(errs.iter().any(|e| e.key == "items.0.link"));
}

#[test]
fn template_validation_rejects_bad_definitions() {
    let mut d = tpl("requisition");
    d.totals[0].expr = Some("SUM(items.line_total) + grand_total".into());
    assert!(d.validate().unwrap_err().contains("grand_total"), "forward reference");
    let mut d = tpl("requisition");
    d.sections[0].columns[4].expr = Some("qty * missing".into());
    assert!(d.validate().is_err());
    let mut d = tpl("timesheet");
    d.fields[0].key = "Week Start".into();
    assert!(d.validate().is_err());
    let mut d = tpl("timesheet");
    d.consent_text = "ok".into();
    assert!(d.validate().is_err());
    let mut d = tpl("timesheet");
    d.fields[1].expr = Some("1".into());
    assert!(d.validate().is_err(), "only calc fields carry expressions");
}

// ── PDF and seal ────────────────────────────────────────────────────────────

fn sample_pdf(signature: Value) -> Vec<u8> {
    let def = tpl("requisition");
    let c = template::compute(&def, &requisition_values()).unwrap();
    render::render(&render::RenderInput {
        def: &def, data: &c.data, doc_id: "doc-1", revision: 1, title: "Purchase requisition – Ada – (test)", template_version: 1,
        signer_name: "Ada Lovelace", signer_code: "E100", signature: &signature, signed_at_display: "2026-12-06 17:00:00 -05:00",
        pdf_date: "D:20261206220000Z", consent_text: template::CONSENT_TEXT,
        audit: vec![render::AuditRow { label: "Client address".into(), value: "10.0.0.5".into() }],
        events: vec![render::Event { at: "2026-12-06".into(), text: "Signed (paren ) and \\ backslash".into() }],
        content_sha256: &"ab".repeat(32), key_fingerprint: "SHA256:00", supersedes: None, preview: false, test: false, roles: vec![], signer_external: false,
    })
}

pub(super) fn drawn() -> Value { json!({"type": "drawn", "width": 600, "height": 200, "strokes": [[[10, 100], [80, 40], [150, 160], [220, 60], [300, 120]], [[320, 100], [420, 100], [500, 60]]]}) }

#[test]
fn pdf_is_well_formed_flat_and_deterministic() {
    let a = sample_pdf(drawn());
    let b = sample_pdf(drawn());
    assert_eq!(a, b, "same input gives the same bytes");
    let text = String::from_utf8_lossy(&a).to_string();
    assert!(text.starts_with("%PDF-1.4"));
    assert!(text.trim_end().ends_with("%%EOF"));
    for banned in ["/JavaScript", "/JS", "/AcroForm", "/OpenAction", "/EmbeddedFile", "/Launch"] {
        assert!(!text.contains(banned), "{banned} must not appear");
    }
    assert!(text.contains("/S /URI /URI (https://www.example.com/valve?id=12)"), "product links are clickable");
    assert!(text.contains("(Audit trail and seal)"));
    assert!(text.contains("/Title <FEFF0050007500720063"), "Info title is a UTF-16 text string");
    assert!(text.contains("\\(paren \\)"), "parentheses are escaped");
    // xref offsets point at their objects (work on bytes: the header comment is binary)
    let latin: String = a.iter().map(|&b| b as char).collect();
    let startxref: usize = latin.rsplit("startxref\n").next().unwrap().lines().next().unwrap().trim().parse().unwrap();
    assert!(a[startxref..].starts_with(b"xref\n"));
    let xref: String = a[startxref..].iter().map(|&b| b as char).collect();
    let count: usize = xref.lines().nth(1).unwrap().split(' ').nth(1).unwrap().trim().parse().unwrap();
    assert!(count > 5);
    for (i, line) in xref.lines().skip(3).take(count - 1).enumerate() {
        let off: usize = line[..10].parse().unwrap();
        assert!(a[off..].starts_with(format!("{} 0 obj", i + 1).as_bytes()), "object {} offset", i + 1);
    }
    let typed = sample_pdf(json!({"type": "typed", "text": "Ada Lovelace"}));
    assert_ne!(a, typed);
    assert!(String::from_utf8_lossy(&typed).contains("(Ada Lovelace) Tj"));
}

#[test]
fn pdf_text_helpers_fit_wrap_and_encode() {
    use super::pdf::{fit, text_width, win_ansi, wrap, Font};
    assert_eq!(text_width("W", Font::Regular, 10.0), 9.44);
    assert!(text_width("Hello", Font::Bold, 10.0) > text_width("Hello", Font::Regular, 10.0));
    let f = fit("A very long product description that will not fit", Font::Regular, 10.0, 80.0);
    assert!(f.ends_with('…') && text_width(&f, Font::Regular, 10.0) <= 80.0);
    let lines = wrap("one two three four five six seven", Font::Regular, 10.0, 60.0);
    assert!(lines.len() > 1 && lines.iter().all(|l| text_width(l, Font::Regular, 10.0) <= 60.0));
    assert_eq!(win_ansi('€'), 0x80);
    assert_eq!(win_ansi('é'), 0xe9);
    assert_eq!(win_ansi('漢'), b'?');
}

#[test]
fn seal_signs_and_detects_changes() {
    let (key, der) = seal::SealKey::generate().unwrap();
    let again = seal::SealKey::from_pkcs8(&der).unwrap();
    assert_eq!(key.fingerprint, again.fingerprint);
    let msg = seal::seal_message("d", 1, "c", "p");
    let sig = key.sign(&msg);
    assert!(seal::verify(&key.public_b64, &msg, &sig));
    assert!(!seal::verify(&key.public_b64, &seal::seal_message("d", 2, "c", "p"), &sig));
    assert!(!seal::verify(&key.public_b64, &seal::seal_message("d", 1, "c", "q"), &sig));
    let (other, _) = seal::SealKey::generate().unwrap();
    assert!(!seal::verify(&other.public_b64, &msg, &sig));
    assert!(!seal::verify(&key.public_b64, &msg, "not-base64!"));
    assert_eq!(seal::canonical_json(&json!({"b": 1, "a": {"d": [2, {"z": 1, "y": 2}], "c": "x"}})), r#"{"a":{"c":"x","d":[2,{"y":2,"z":1}]},"b":1}"#);
    assert_eq!(seal::sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

#[test]
fn seal_key_file_is_private_and_stable() {
    let dir = std::env::temp_dir().join(format!("esign-key-{}", Uuid::new_v4()));
    let path = dir.join("seal.pk8");
    let a = seal::load_or_create(&path).unwrap();
    let b = seal::load_or_create(&path).unwrap();
    assert_eq!(a.fingerprint, b.fingerprint);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn signatures_are_validated() {
    assert!(clean_signature(&json!({"type": "typed", "text": "Ada Lovelace"}), "Ada").is_ok());
    assert!(clean_signature(&json!({"type": "typed", "text": "A"}), "Ada").is_err());
    assert!(clean_signature(&json!({"type": "drawn", "width": 600, "height": 200, "strokes": [[[1, 1], [2, 2]]]}), "Ada").is_err(), "a dot is not a signature");
    assert!(clean_signature(&json!({"type": "drawn", "width": 600, "height": 200, "strokes": []}), "Ada").is_err());
    assert!(clean_signature(&json!({"type": "image", "data": "x"}), "Ada").is_err());
    let s = clean_signature(&json!({"type": "drawn", "width": 600, "height": 200, "strokes": [[[-50, 10], [900, 190], [300, 100], [310, 120], [320, 90], [330, 80], [340, 70], [350, 60]]]}), "Ada").unwrap();
    assert_eq!(s["strokes"][0][0], json!([0.0, 10.0]), "points are clamped to the pad");
    let many: Vec<Value> = (0..9000).map(|i| json!([i % 600, i % 200])).collect();
    assert!(clean_signature(&json!({"type": "drawn", "width": 600, "height": 200, "strokes": [many]}), "Ada").is_err());
}

#[test]
fn pins_codes_and_cards_are_normalised() {
    assert!(clean_pin("4821").is_ok());
    for bad in ["123", "123456789", "12a4", "1111", "1234", "4321", "0000"] { assert!(clean_pin(bad).is_err(), "{bad}"); }
    assert_eq!(clean_code(" e-100 ").unwrap(), "E-100");
    assert!(clean_code("E 100").is_err());
    assert_eq!(normalize_card_uid("04:A2:3b:9c").as_deref(), Some("04A23B9C"));
    assert!(normalize_card_uid("12").is_none());
    assert_eq!(card_hash("04A23B9C"), card_hash(&normalize_card_uid("04 a2 3b 9c").unwrap()));
}

#[test]
fn revisions_and_audit_are_append_only_in_code() {
    let src = [include_str!("mod.rs"), include_str!("template.rs"), include_str!("render.rs")].concat();
    for banned in ["UPDATE esign_revisions", "DELETE FROM esign_revisions", "UPDATE esign_audit", "DELETE FROM esign_audit", "DELETE FROM esign_documents"] {
        assert!(!src.contains(banned), "{banned} must never be issued");
    }
}

// ── HTTP flow on PostgreSQL ─────────────────────────────────────────────────────

fn init_key() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let p = std::env::temp_dir().join(format!("esign-test-key-{}.pk8", Uuid::new_v4()));
        std::env::set_var("SCREENTRA_ESIGN_KEY_PATH", &p);
    });
}

pub(super) async fn test_repo() -> ClientRepository {
    init_key();
    crate::test_db::repo().await
}

thread_local! {
    // Each test (own thread) gets its own client address, so the shared
    // per-address sign-in rate limit does not couple parallel tests.
    static TEST_ADDR: std::net::SocketAddr = {
        let n = Uuid::new_v4().as_bytes().to_owned();
        std::net::SocketAddr::from(([127, n[0], n[1], n[2].max(1)], 40000))
    };
}

pub(super) fn app(repo: &ClientRepository) -> Router {
    router::<ClientRepository>()
        .layer(Extension(crate::middleware::AuthenticatedPrincipal { username: "admin".into(), role: "admin".into() }))
        .layer(Extension(ConnectInfo(TEST_ADDR.with(|a| *a))))
        .with_state(repo.clone())
}

pub(super) struct Resp { pub(super) status: StatusCode, pub(super) body: Value, pub(super) bytes: Vec<u8>, pub(super) headers: HeaderMap }

pub(super) async fn send(repo: &ClientRepository, method: &str, uri: &str, body: Option<Value>, headers: &[(&str, &str)]) -> Resp {
    let mut b = Request::builder().method(method).uri(uri);
    for (k, v) in headers { b = b.header(*k, *v); }
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    raw(repo, req).await
}

pub(super) async fn raw(repo: &ClientRepository, req: Request<Body>) -> Resp {
    let res = app(repo).oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = to_bytes(res.into_body(), 64 * 1024 * 1024).await.unwrap().to_vec();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Resp { status, body, bytes, headers }
}

pub(super) async fn setup(repo: &ClientRepository) -> (String, String) {
    for (code, name, pin) in [("E100", "Ada Lovelace", "4821"), ("E200", "Grace Hopper", "7395")] {
        let r = send(repo, "POST", "/api/esign/signers", Some(json!({"code": code, "name": name, "pin": pin, "email": "x@example.com"})), &[]).await;
        assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
        assert_eq!(r.body["has_pin"], json!(true));
        assert!(r.body.get("pin_hash").is_none(), "hash is never returned");
    }
    let k = send(repo, "POST", "/api/esign/kiosks", Some(json!({"name": "Maintenance room"})), &[]).await;
    assert_eq!(k.status, StatusCode::OK);
    let key = k.body["key"].as_str().unwrap().to_string();
    assert!(k.body["path"].as_str().unwrap().starts_with("/esign-kiosk.html#k="));
    let id = send(repo, "POST", "/api/esign/kiosk/identify", Some(json!({"code": "e100", "pin": "4821"})), &[("x-esign-kiosk", &key)]).await;
    assert_eq!(id.status, StatusCode::OK, "{:?}", id.body);
    assert_eq!(id.body["signer"]["name"], json!("Ada Lovelace"));
    assert_eq!(id.body["idle_seconds"], json!(60));
    (key, id.body["token"].as_str().unwrap().to_string())
}

async fn template_id(repo: &ClientRepository, key: &str, kind: &str) -> String {
    let c = send(repo, "GET", "/api/esign/kiosk/config", None, &[("x-esign-kiosk", key)]).await;
    assert_eq!(c.status, StatusCode::OK);
    c.body["templates"].as_array().unwrap().iter().find(|t| t["kind"] == json!(kind)).unwrap()["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn kiosk_signing_flow_seals_verifies_and_revises() {
    let repo = test_repo().await;
    let (key, token) = setup(&repo).await;
    let ts = template_id(&repo, &key, "timesheet").await;
    let h = [("x-esign-kiosk", key.as_str()), ("x-esign-session", token.as_str()), ("user-agent", "KioskTest/1.0")];

    // Wrong client total: refused, nothing stored.
    let mut values = timesheet_values();
    values["fields"]["total_hours"] = json!(99);
    let bad = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"template_id": ts, "values": values, "signature": drawn(), "consent": true})), &h).await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad.body["mismatches"][0]["key"], json!("total_hours"));
    // No consent: refused.
    let nc = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"template_id": ts, "values": timesheet_values(), "signature": drawn(), "consent": false})), &h).await;
    assert_eq!(nc.status, StatusCode::BAD_REQUEST);
    assert_eq!(send(&repo, "GET", "/api/esign/documents", None, &[]).await.body["documents"].as_array().unwrap().len(), 0);

    // Correct submission.
    let mut values = timesheet_values();
    values["fields"]["total_hours"] = json!(51);
    let ok = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"template_id": ts, "values": values, "signature": drawn(), "consent": true})), &h).await;
    assert_eq!(ok.status, StatusCode::OK, "{:?}", ok.body);
    let doc = ok.body["document_id"].as_str().unwrap().to_string();
    assert_eq!(ok.body["revision"], json!(1));
    assert_eq!(ok.body["data"]["fields"]["overtime_hours"], json!(11.0));

    // Listed, with period and amount for the per-person view.
    let list = send(&repo, "GET", "/api/esign/documents?kind=timesheet", None, &[]).await;
    assert_eq!(list.body["documents"][0]["period"], json!("2026-12-07"));
    assert_eq!(list.body["documents"][0]["amount"], json!("51"));
    let people = send(&repo, "GET", "/api/esign/timesheets", None, &[]).await;
    assert_eq!(people.body["people"][0]["signer"]["code"], json!("E100"));
    assert_eq!(people.body["people"][0]["total_hours"], json!(51.0));

    // PDF download, then verification of the exact bytes.
    let pdf = send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/pdf"), None, &[]).await;
    assert_eq!(pdf.status, StatusCode::OK);
    assert_eq!(pdf.headers.get("content-type").unwrap(), "application/pdf");
    assert!(pdf.bytes.starts_with(b"%PDF-"));
    let pdf_text = String::from_utf8_lossy(&pdf.bytes).to_string();
    assert!(pdf_text.contains("(Ada Lovelace) Tj") && pdf_text.contains("Maintenance room"));
    assert!(pdf_text.contains(ok.body["content_sha256"].as_str().unwrap()), "the content hash is printed on the audit page");
    let verify = |bytes: Vec<u8>| { let repo = repo.clone(); async move { raw(&repo, Request::builder().method("POST").uri("/api/esign/verify").header("content-type", "application/pdf").body(Body::from(bytes)).unwrap()).await } };
    let v = verify(pdf.bytes.clone()).await;
    assert_eq!(v.status, StatusCode::OK);
    assert_eq!(v.body["valid"], json!(true), "{:?}", v.body);
    assert_eq!(v.body["document_id"], json!(doc));
    assert_eq!(v.body["superseded"], json!(false));
    // One changed byte breaks it.
    let mut tampered = pdf.bytes.clone();
    let at = pdf_text.find("(Ada Lovelace) Tj").unwrap() + 1;
    tampered[at] = b'E';
    assert_eq!(verify(tampered).await.body["valid"], json!(false));
    assert_eq!(verify(b"not a pdf".to_vec()).await.body["valid"], json!(false));
    let stored = send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/verify"), None, &[]).await;
    assert_eq!(stored.body["valid"], json!(true));
    assert_eq!(stored.body["checks"], json!({"file_hash": true, "content_hash": true, "server_signature": true}));

    // Correction: needs a reason, makes revision 2; revision 1 still verifies and shows as superseded.
    let mut fixed = timesheet_values();
    fixed["sections"]["entries"][5]["time_out"] = json!("15:00");
    let no_reason = send(&repo, "POST", &format!("/api/esign/kiosk/documents/{doc}/revisions"), Some(json!({"values": fixed, "signature": {"type": "typed", "text": "Ada Lovelace"}, "consent": true})), &h).await;
    assert_eq!(no_reason.status, StatusCode::BAD_REQUEST);
    let rev = send(&repo, "POST", &format!("/api/esign/kiosk/documents/{doc}/revisions"), Some(json!({"values": fixed, "signature": {"type": "typed", "text": "Ada Lovelace"}, "consent": true, "reason": "Left early on Friday"})), &h).await;
    assert_eq!(rev.status, StatusCode::OK, "{:?}", rev.body);
    assert_eq!(rev.body["revision"], json!(2));
    assert_eq!(rev.body["data"]["fields"]["total_hours"], json!(47.0));
    let v1 = verify(pdf.bytes.clone()).await;
    assert_eq!(v1.body["valid"], json!(true));
    assert_eq!(v1.body["superseded"], json!(true));
    assert_eq!(v1.body["current_revision"], json!(2));
    let detail = send(&repo, "GET", &format!("/api/esign/documents/{doc}"), None, &[]).await;
    assert_eq!(detail.body["revisions"].as_array().unwrap().len(), 2);
    assert_eq!(detail.body["revisions"][0]["reason"], json!("Left early on Friday"));
    let pdf2 = send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/2/pdf"), None, &[]).await;
    assert!(String::from_utf8_lossy(&pdf2.bytes).contains("This revision replaces revision 1"));

    // Someone else cannot sign a correction of Ada's timesheet.
    let other = send(&repo, "POST", "/api/esign/kiosk/identify", Some(json!({"code": "E200", "pin": "7395"})), &[("x-esign-kiosk", &key)]).await;
    let ot = other.body["token"].as_str().unwrap().to_string();
    let deny = send(&repo, "POST", &format!("/api/esign/kiosk/documents/{doc}/revisions"), Some(json!({"values": fixed, "signature": {"type": "typed", "text": "Grace"}, "consent": true, "reason": "x"})), &[("x-esign-kiosk", &key), ("x-esign-session", &ot)]).await;
    assert_eq!(deny.status, StatusCode::FORBIDDEN);
    // Grace signing in ended Ada's kiosk session (one person at a time).
    let gone = send(&repo, "GET", "/api/esign/kiosk/documents", None, &h).await;
    assert_eq!(gone.status, StatusCode::UNAUTHORIZED);
    // Grace cannot read Ada's document through the kiosk.
    let peek = send(&repo, "GET", &format!("/api/esign/kiosk/documents/{doc}"), None, &[("x-esign-kiosk", &key), ("x-esign-session", &ot)]).await;
    assert_eq!(peek.status, StatusCode::NOT_FOUND);

    // Audit trail.
    let audit = send(&repo, "GET", &format!("/api/esign/audit?document={doc}"), None, &[]).await;
    let actions: Vec<&str> = audit.body["events"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert!(actions.contains(&"signed") && actions.contains(&"revised") && actions.contains(&"pdf_downloaded") && actions.contains(&"verified"), "{actions:?}");
}

#[tokio::test]
async fn requisition_export_csv_is_formula_safe_and_links_survive() {
    let repo = test_repo().await;
    let (key, token) = setup(&repo).await;
    let rq = template_id(&repo, &key, "requisition").await;
    let h = [("x-esign-kiosk", key.as_str()), ("x-esign-session", token.as_str())];
    let ok = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"template_id": rq, "values": requisition_values(), "signature": drawn(), "consent": true})), &h).await;
    assert_eq!(ok.status, StatusCode::OK, "{:?}", ok.body);
    let csv = send(&repo, "GET", "/api/esign/export.csv?kind=requisition", None, &[]).await;
    assert_eq!(csv.status, StatusCode::OK);
    let text = String::from_utf8(csv.bytes).unwrap();
    let lines: Vec<&str> = text.trim_start_matches('\u{feff}').lines().collect();
    assert!(lines[0].starts_with("document_id,revision,signed_at,employee_code,employee_name,department"), "{}", lines[0]);
    assert!(lines[0].contains("items.link") && lines[0].contains("grand_total"));
    assert_eq!(lines.len(), 4, "one line per item");
    assert!(text.contains("https://www.example.com/valve?id=12"));
    assert!(text.contains("\"'=HYPERLINK(\"\"http://evil\"\")\""), "formula cells are neutralised: {text}");
    assert!(text.contains(",45.66,"));
    let missing = send(&repo, "GET", "/api/esign/export.csv", None, &[]).await;
    assert_eq!(missing.status, StatusCode::BAD_REQUEST);
}

#[test]
fn lockout_length_doubles_and_caps() {
    assert_eq!(super::lockout_seconds(0), 300);
    assert_eq!(super::lockout_seconds(1), 600);
    assert_eq!(super::lockout_seconds(3), 2400);
    assert_eq!(super::lockout_seconds(9), super::MAX_LOCKOUT_SECONDS);
    assert_eq!(super::lockout_seconds(u32::MAX), super::MAX_LOCKOUT_SECONDS);
}

#[tokio::test]
async fn repeated_pin_lockouts_escalate_until_an_admin_unlocks() {
    let repo = test_repo().await;
    let _ = setup(&repo).await;
    let id = q(&repo, "SELECT id FROM esign_signers WHERE code = 'E200'", &[]).await.unwrap()[0][0].s();
    let lock_len = |repo: ClientRepository| async move {
        let rows = q(&repo, "SELECT locked_until FROM esign_signers WHERE code = 'E200'", &[]).await.unwrap();
        let until = super::parse_time(&rows[0][0].text().expect("locked")).unwrap();
        (until - Utc::now()).num_seconds()
    };
    let lock_out = || async {
        for _ in 0..5 {
            // Call identify directly: the HTTP route's per-address rate limit would stop a test this long.
            let _ = super::identify(&repo, Identifier::Code("E200".into()), "0001", "kiosk:test", 60, "127.0.0.1").await;
        }
    };
    let expire = || async {
        // Let the current lockout lapse without an admin unlock.
        x(&repo, "UPDATE esign_signers SET locked_until = ?1 WHERE code = 'E200'", &[DVal::t((Utc::now() - chrono::Duration::seconds(1)).to_rfc3339())]).await.unwrap();
    };
    lock_out().await;
    let first = lock_len(repo.clone()).await;
    assert!((290..=300).contains(&first), "first lockout is 5 minutes: {first}");
    expire().await;
    lock_out().await;
    let second = lock_len(repo.clone()).await;
    assert!((590..=600).contains(&second), "second lockout doubles: {second}");
    expire().await;
    lock_out().await;
    let third = lock_len(repo.clone()).await;
    assert!((1190..=1200).contains(&third), "third lockout doubles again: {third}");
    let audit = q(&repo, "SELECT detail_json FROM esign_audit WHERE signer_id = ?1 AND action = 'identify_lockout' ORDER BY at", &[DVal::t(&id)]).await.unwrap();
    assert_eq!(audit.len(), 3);
    assert!(audit[2][0].s().contains("\"lockout_seconds\":1200"), "{}", audit[2][0].s());

    // An admin unlock resets the escalation.
    let unlock = send(&repo, "PATCH", &format!("/api/esign/signers/{id}"), Some(json!({"unlock": true})), &[]).await;
    assert_eq!(unlock.body["locked_until"], Value::Null);
    lock_out().await;
    let after_unlock = lock_len(repo.clone()).await;
    assert!((290..=300).contains(&after_unlock), "escalation resets after an admin unlock: {after_unlock}");
}

#[tokio::test]
async fn pin_lockout_idle_timeout_and_revoked_kiosk() {
    let repo = test_repo().await;
    let (key, token) = setup(&repo).await;
    let kh = [("x-esign-kiosk", key.as_str())];
    // Unknown person and wrong PIN look the same.
    let unknown = send(&repo, "POST", "/api/esign/kiosk/identify", Some(json!({"code": "NOPE", "pin": "4821"})), &kh).await;
    assert_eq!(unknown.status, StatusCode::UNAUTHORIZED);
    // Five wrong PINs lock E200 out, even with the right PIN afterwards.
    for _ in 0..5 {
        let r = send(&repo, "POST", "/api/esign/kiosk/identify", Some(json!({"code": "E200", "pin": "0001"})), &kh).await;
        assert!(r.status == StatusCode::UNAUTHORIZED || r.status == StatusCode::TOO_MANY_REQUESTS, "{}", r.status);
    }
    let locked = send(&repo, "POST", "/api/esign/admin-unused", None, &[]).await;
    assert_eq!(locked.status, StatusCode::NOT_FOUND);
    let rows = q(&repo, "SELECT locked_until FROM esign_signers WHERE code = 'E200'", &[]).await.unwrap();
    assert!(rows[0][0].text().is_some(), "E200 is locked");
    let id = q(&repo, "SELECT id FROM esign_signers WHERE code = 'E200'", &[]).await.unwrap()[0][0].s();
    let still = super::identify(&repo, Identifier::Code("E200".into()), "7395", "kiosk:test", 60, "127.0.0.1").await;
    assert_eq!(still.err().map(|r| r.status()), Some(StatusCode::TOO_MANY_REQUESTS));
    let unlock = send(&repo, "PATCH", &format!("/api/esign/signers/{id}"), Some(json!({"unlock": true})), &[]).await;
    assert_eq!(unlock.body["locked_until"], Value::Null);
    assert!(super::identify(&repo, Identifier::Code("E200".into()), "7395", "kiosk:test", 60, "127.0.0.1").await.is_ok());

    // Idle timeout is enforced by the server too.
    let h = [("x-esign-kiosk", key.as_str()), ("x-esign-session", token.as_str())];
    assert_eq!(send(&repo, "POST", "/api/esign/kiosk/ping", Some(json!({})), &h).await.status, StatusCode::OK);
    let old = (Utc::now() - chrono::Duration::seconds(120)).to_rfc3339();
    x(&repo, "UPDATE esign_sessions SET last_seen_at = ?1 WHERE token_hash = ?2", &[DVal::t(old), DVal::t(token_hash(&token))]).await.unwrap();
    let expired = send(&repo, "POST", "/api/esign/kiosk/ping", Some(json!({})), &h).await;
    assert_eq!(expired.status, StatusCode::UNAUTHORIZED);
    assert!(expired.body["error"].as_str().unwrap().contains("inactivity"));

    // Without a kiosk key, or after revoking it, nothing works.
    assert_eq!(send(&repo, "GET", "/api/esign/kiosk/config", None, &[]).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&repo, "GET", "/api/esign/kiosk/config", None, &[("x-esign-kiosk", "wrong-key-wrong-key-wrong")]).await.status, StatusCode::UNAUTHORIZED);
    let kid = send(&repo, "GET", "/api/esign/kiosks", None, &[]).await.body["kiosks"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(send(&repo, "DELETE", &format!("/api/esign/kiosks/{kid}"), None, &[]).await.status, StatusCode::OK);
    assert_eq!(send(&repo, "GET", "/api/esign/kiosk/config", None, &kh).await.status, StatusCode::UNAUTHORIZED);

    // A card UID (keyboard-wedge reader) identifies once assigned; the PIN is still required.
    send(&repo, "PATCH", &format!("/api/esign/signers/{id}"), Some(json!({"card_uid": "04:A2:3B:9C:11"})), &[]).await;
    assert!(super::identify(&repo, Identifier::Card("04a23b9c11".into()), "7395", "kiosk:test", 60, "127.0.0.1").await.is_ok());
    assert!(super::identify(&repo, Identifier::Card("04a23b9c11".into()), "1357", "kiosk:test", 60, "127.0.0.1").await.is_err());
}

#[tokio::test]
async fn admin_console_signing_uses_its_own_session_origin() {
    let repo = test_repo().await;
    let (key, kiosk_token) = setup(&repo).await;
    let ts = template_id(&repo, &key, "timesheet").await;
    // A kiosk session cannot be used from the admin console.
    let cross = send(&repo, "POST", "/api/esign/documents", Some(json!({"template_id": ts, "values": timesheet_values(), "signature": drawn(), "consent": true})), &[("x-esign-session", &kiosk_token)]).await;
    assert_eq!(cross.status, StatusCode::UNAUTHORIZED);
    let s = send(&repo, "POST", "/api/esign/identify", Some(json!({"code": "E200", "pin": "7395"})), &[]).await;
    assert_eq!(s.status, StatusCode::OK);
    assert_eq!(s.body["idle_seconds"], json!(ADMIN_SESSION_IDLE_SECONDS));
    let tok = s.body["token"].as_str().unwrap().to_string();
    let ok = send(&repo, "POST", "/api/esign/documents", Some(json!({"template_id": ts, "values": timesheet_values(), "signature": {"type": "typed", "text": "Grace Hopper"}, "consent": true})), &[("x-esign-session", &tok)]).await;
    assert_eq!(ok.status, StatusCode::OK, "{:?}", ok.body);
    let rows = q(&repo, "SELECT origin FROM esign_revisions", &[]).await.unwrap();
    assert_eq!(rows[0][0].s(), "admin:admin");
    let c = send(&repo, "POST", "/api/esign/compute", Some(json!({"template_id": ts, "values": timesheet_values()})), &[]).await;
    assert_eq!(c.body["ok"], json!(true));
    assert_eq!(c.body["data"]["fields"]["total_hours"], json!(51.0));
    let st = send(&repo, "GET", "/api/esign/status", None, &[]).await;
    assert!(st.body["seal"]["key"].as_str().unwrap().starts_with("SHA256:"));
    assert!(st.body["libraries"].as_array().unwrap().iter().all(|l| !l["license"].as_str().unwrap().contains("AGPL")));
}

#[tokio::test]
async fn custom_templates_are_validated_and_versioned() {
    let repo = test_repo().await;
    let mut def = tpl("requisition");
    def.kind = "tooling".into();
    def.name = "Tool request".into();
    let r = send(&repo, "POST", "/api/esign/templates", Some(json!({"definition": def, "slug": "tool-request"})), &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["version"], json!(1));
    let id = r.body["id"].as_str().unwrap().to_string();
    let mut d2 = def.clone();
    d2.description = "Changed".into();
    let u = send(&repo, "PUT", &format!("/api/esign/templates/{id}"), Some(json!({"definition": d2})), &[]).await;
    assert_eq!(u.body["version"], json!(2));
    let mut bad = def.clone();
    bad.totals[0].expr = Some("eval(1)".into());
    let b = send(&repo, "POST", "/api/esign/templates", Some(json!({"definition": bad, "slug": "bad-one"})), &[]).await;
    assert_eq!(b.status, StatusCode::BAD_REQUEST);
    let dup = send(&repo, "POST", "/api/esign/templates", Some(json!({"definition": def, "slug": "tool-request"})), &[]).await;
    assert_eq!(dup.status, StatusCode::CONFLICT);
    let list = send(&repo, "GET", "/api/esign/templates", None, &[]).await;
    assert_eq!(list.body["templates"].as_array().unwrap().len(), 3, "two built-ins plus the custom form");
}

// ── Cross-language parity fixture (read by tests/esign-expr.integration.js) ──

const PARITY_EXPRS: &[&str] = &[
    "1 + 2 * 3", "(1 + 2) * 3", "-2 * -3", "10 % 4", "7 / 2", "1 / 0", "0.1 + 0.2", "ROUND(2.345, 2)", "ROUND(1.005, 2)", "ROUND(-2.5)",
    "ROUND(1234.5678, -2)", "MAX(1, 5, 3)", "MIN(4, 2)", "AVG(1, 2, 4)", "COUNT(1, '', NULL, 'x')", "ABS(-3) + FLOOR(2.7) + CEIL(0.2)",
    "IF(2 > 1 AND NOT FALSE, 'yes', 'no')", "IF(1 >= 2 || 1 == 1, 1, 0)", "COALESCE(NULL, '', 7)", "'a' == 'a'", "'b' > 'a'", "3 != 3",
    "HOURS('08:00', '16:30')", "HOURS('22:00', '06:00')", "MINUTES('09:15', '09:45')", "HOURS('25:00', '06:00')", "HOURS('', '06:00')",
    "DAYS('2026-12-07', '2026-12-13')", "DAYS('2026-02-28', '2026-03-01')", "DAYS('2026-02-30', '2026-03-01')", "DAYS('2024-02-28', '2024-03-01')",
    "ROUND(MAX(HOURS('07:00', '15:45') - 30 / 60, 0), 2)", "ROUND(3 * 12.49, 2)", "ROUND(1.5 * 3.333, 2)", "SUM(1, 2, 3) * 1.07",
];

const PARITY_REJECT: &[&str] = &["eval('1')", "require('fs')", "a[0]", "1 +", "(1", "1 2", "SUM()", "IF(1,2)", "`1`", "'open", "x = 1", "a..b", "constructor", "__proto__"];

fn parity_fixture() -> Value {
    let exprs: Vec<Value> = PARITY_EXPRS.iter().map(|s| json!({"expr": s, "result": ev(s).to_json()})).collect();
    let cases: Vec<Value> = [("timesheet", timesheet_values()), ("requisition", requisition_values())]
        .into_iter()
        .map(|(kind, values)| {
            let def = tpl(kind);
            let c = template::compute(&def, &values).unwrap();
            json!({"kind": kind, "definition": def, "values": values, "computed": c.data})
        })
        .collect();
    let links = json!({
        "ok": ["https://example.com/item?a=1", "http://supplier.example/rings"],
        "bad": ["javascript:alert(1)", "data:text/html,x", "file:///etc/passwd", "ftp://x.example/", "https://user:pw@example.com/", "example.com/item", "https://exa mple.com"],
    });
    json!({"note": "Generated by esign::tests::parity_fixture_is_current (ESIGN_UPDATE_FIXTURE=1 to rewrite)", "exprs": exprs, "reject": PARITY_REJECT, "cases": cases, "links": links})
}

#[test]
fn parity_fixture_is_current() {
    for s in PARITY_REJECT {
        assert!(expr::parse(s).and_then(|e| expr::eval(&e, &|_| None)).is_err(), "{s:?} must be rejected");
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/esign-parity.json");
    let want = parity_fixture();
    if std::env::var("ESIGN_UPDATE_FIXTURE").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string_pretty(&want).unwrap() + "\n").unwrap();
    }
    let have: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("run with ESIGN_UPDATE_FIXTURE=1 to create the fixture")).unwrap();
    assert_eq!(have, want, "tests/fixtures/esign-parity.json is stale; rerun with ESIGN_UPDATE_FIXTURE=1");
}

// ── Step 2: add-on gate, builder, layouts that fill forms ───────────────────

#[tokio::test]
async fn addon_gate_hides_routes_and_keeps_data() {
    let repo = test_repo().await;
    let (key, _token) = setup(&repo).await;
    assert_eq!(send(&repo, "GET", "/esign-kiosk.html", None, &[]).await.status, StatusCode::OK);
    gate::force_for_test(Some(false));
    for (m, uri) in [("GET", "/api/esign/templates"), ("GET", "/api/esign/signers"), ("POST", "/api/esign/kiosk/identify"), ("GET", "/api/esign/kiosk/config"), ("GET", "/esign-kiosk.html"), ("GET", "/api/esign/drafts")] {
        let r = send(&repo, m, uri, if m == "POST" { Some(json!({})) } else { None }, &[("x-esign-kiosk", key.as_str())]).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{m} {uri} must be hidden while the add-on is off");
    }
    gate::force_for_test(Some(true));
    let s = send(&repo, "GET", "/api/esign/signers", None, &[]).await;
    assert_eq!(s.status, StatusCode::OK);
    assert_eq!(s.body["signers"].as_array().unwrap().len(), 2, "turning the add-on off and on keeps the data");
    assert_eq!(send(&repo, "GET", "/api/esign/kiosk/config", None, &[("x-esign-kiosk", key.as_str())]).await.status, StatusCode::OK);
    gate::force_for_test(None);
}

#[test]
fn addon_manifest_declares_the_admin_page_and_only_its_own() {
    let m: crate::addons::AddonManifest = serde_json::from_str(include_str!("../../addon-packages/screentra-esign/manifest.json")).unwrap();
    crate::addons::validate_manifest(&m).unwrap();
    assert_eq!(m.id, ADDON_ID);
    assert_eq!(m.admin_pages[0].id, gate::ADMIN_PAGE);
    let mut other = m.clone();
    other.id = "example.thief".into();
    assert!(crate::addons::validate_manifest(&other).is_err(), "another add-on cannot claim the e-sign page");
    let mut unknown = m.clone();
    unknown.admin_pages[0].id = "billing".into();
    assert!(crate::addons::validate_manifest(&unknown).is_err());
}

#[test]
fn builder_field_rules_signature_choices_and_groups() {
    let mut def = tpl("requisition");
    def.fields.push(template::FieldDef { key: "approver_sig".into(), label: "Requested by".into(), field_type: "signature".into(), ..Default::default() });
    def.validate().unwrap();
    assert_eq!(def.signature_label(), "Requested by");
    let c = template::compute(&def, &requisition_values()).unwrap();
    assert!(c.data["fields"].get("approver_sig").is_none(), "a signature field holds no value");
    let mut two = def.clone();
    two.fields.push(template::FieldDef { key: "sig2".into(), label: "Second".into(), field_type: "signature".into(), ..Default::default() });
    assert!(two.validate().unwrap_err().contains("at most one signature"));
    let mut in_formula = def.clone();
    in_formula.totals.push(template::FieldDef { key: "z".into(), label: "Z".into(), field_type: "calc".into(), expr: Some("approver_sig + 1".into()), ..Default::default() });
    assert!(in_formula.validate().is_err(), "a signature cannot be used in a formula");
    let mut no_options = def.clone();
    no_options.fields.push(template::FieldDef { key: "shift".into(), label: "Shift".into(), field_type: "select".into(), ..Default::default() });
    assert!(no_options.validate().unwrap_err().contains("option"));
    let mut grouped = def.clone();
    grouped.signer_roles = vec![json!({"key": "signer", "label": "Requested by", "groups": ["Shop floor"]})];
    grouped.validate().unwrap();
    assert_eq!(grouped.signer_groups(), vec!["Shop floor".to_string()]);
    grouped.signer_roles = vec![json!({"key": "signer", "label": "x", "groups": ["bad<group>"]})];
    assert!(grouped.validate().is_err());
    // Drafts skip required values, minimum rows and whole-form checks, but not bad values.
    let ts = tpl("timesheet");
    assert!(template::compute(&ts, &json!({})).is_err());
    let d = template::compute_draft(&ts, &json!({})).unwrap();
    assert_eq!(d.data["fields"]["total_hours"], json!(0.0));
    assert!(template::compute_draft(&ts, &json!({"sections": {"entries": [{"date": "2026-12-07", "time_in": "25:00", "time_out": "08:00"}]}})).is_err());
}

#[tokio::test]
async fn builder_duplicate_versions_archive_and_preview() {
    let repo = test_repo().await;
    let (key, token) = setup(&repo).await;
    let h = [("x-esign-kiosk", key.as_str()), ("x-esign-session", token.as_str())];
    let ts = template_id(&repo, &key, "timesheet").await;
    let dup = send(&repo, "POST", &format!("/api/esign/templates/{ts}/duplicate"), Some(json!({"name": "Night shift timesheet"})), &[]).await;
    assert_eq!(dup.status, StatusCode::OK, "{:?}", dup.body);
    assert_eq!(dup.body["version"], json!(1));
    assert_eq!(dup.body["builtin"], json!(false));
    assert_eq!(dup.body["slug"], json!("night-shift-timesheet"));
    let id = dup.body["id"].as_str().unwrap().to_string();
    let again = send(&repo, "POST", &format!("/api/esign/templates/{ts}/duplicate"), None, &[]).await;
    assert_eq!(again.body["name"], json!("Weekly timesheet (copy)"));

    // Sign one document on version 1.
    let mut values = timesheet_values();
    values["fields"]["total_hours"] = json!(51);
    let signed = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"template_id": id, "values": values, "signature": drawn(), "consent": true})), &h).await;
    assert_eq!(signed.status, StatusCode::OK, "{:?}", signed.body);
    let doc = signed.body["document_id"].as_str().unwrap().to_string();

    // Builder save: new field + signature marker = version 2; a bad formula is refused.
    let mut def: Definition = serde_json::from_value(dup.body["definition"].clone()).unwrap();
    def.fields.push(template::FieldDef { key: "supervisor".into(), label: "Supervisor".into(), field_type: "text".into(), ..Default::default() });
    def.fields.push(template::FieldDef { key: "sig".into(), label: "Employee signature".into(), field_type: "signature".into(), ..Default::default() });
    let saved = send(&repo, "PUT", &format!("/api/esign/templates/{id}"), Some(json!({"definition": def})), &[]).await;
    assert_eq!(saved.status, StatusCode::OK, "{:?}", saved.body);
    assert_eq!(saved.body["version"], json!(2));
    let unchanged = send(&repo, "PUT", &format!("/api/esign/templates/{id}"), Some(json!({"definition": def})), &[]).await;
    assert_eq!(unchanged.body["version"], json!(2), "saving without changes adds no version");
    let mut bad = def.clone();
    bad.totals[0].expr = Some("SUM(entries.hours) + later_total".into());
    assert_eq!(send(&repo, "PUT", &format!("/api/esign/templates/{id}"), Some(json!({"definition": bad})), &[]).await.status, StatusCode::BAD_REQUEST);
    let versions = send(&repo, "GET", &format!("/api/esign/templates/{id}/versions"), None, &[]).await;
    assert_eq!(versions.body["versions"].as_array().unwrap().len(), 2);
    assert_eq!(versions.body["versions"][1]["signed_revisions"], json!(1));
    // The signed document stays on version 1.
    let d = send(&repo, "GET", &format!("/api/esign/documents/{doc}"), None, &[]).await;
    assert_eq!(d.body["revisions"][0]["template_version"], json!(1), "{:?}", d.body["revisions"][0]);
    assert_eq!(send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/verify"), None, &[]).await.body["valid"], json!(true));

    // Preview: an unsaved definition, served under a random name.
    let pv = send(&repo, "POST", "/api/esign/templates/preview", Some(json!({"definition": def, "values": timesheet_values()})), &[]).await;
    assert_eq!(pv.status, StatusCode::OK, "{:?}", pv.body);
    let url = pv.body["url"].as_str().unwrap().to_string();
    assert!(url.starts_with("/api/esign/preview/") && url.ends_with(".pdf"));
    let pdf = send(&repo, "GET", &url, None, &[]).await;
    assert_eq!(pdf.status, StatusCode::OK);
    assert!(pdf.bytes.starts_with(b"%PDF-"));
    let text = String::from_utf8_lossy(&pdf.bytes).to_string();
    assert!(text.contains("PREVIEW") && text.contains("Employee signature"), "watermarked and uses the signature label");
    assert_eq!(send(&repo, "GET", "/api/esign/preview/nope.pdf", None, &[]).await.status, StatusCode::NOT_FOUND);
    assert!(crate::middleware::tests_support_is_open(&url, "GET"), "an iframe can load the preview without the admin token");
    assert!(!crate::middleware::tests_support_is_open("/api/esign/templates", "GET"));

    // Archive: gone from the kiosk, documents stay.
    let arch = send(&repo, "PUT", &format!("/api/esign/templates/{id}"), Some(json!({"definition": def, "archived": true})), &[]).await;
    assert_eq!(arch.body["archived"], json!(true));
    let cfg = send(&repo, "GET", "/api/esign/kiosk/config", None, &[("x-esign-kiosk", key.as_str())]).await;
    assert!(!cfg.body["templates"].as_array().unwrap().iter().any(|t| t["id"] == json!(id)));
    assert_eq!(send(&repo, "GET", &format!("/api/esign/documents/{doc}"), None, &[]).await.status, StatusCode::OK);

    // Kiosk settings: limit forms and link a display.
    let kiosks = send(&repo, "GET", "/api/esign/kiosks", None, &[]).await;
    let kid = kiosks.body["kiosks"][0]["id"].as_str().unwrap().to_string();
    let upd = send(&repo, "PUT", &format!("/api/esign/kiosks/{kid}"), Some(json!({"template_ids": ["timesheet"], "client_id": "display-7", "idle_seconds": 90})), &[]).await;
    assert_eq!(upd.status, StatusCode::OK, "{:?}", upd.body);
    assert_eq!(upd.body["client_id"], json!("display-7"));
    assert_eq!(upd.body["idle_seconds"], json!(90));
    let cfg = send(&repo, "GET", "/api/esign/kiosk/config", None, &[("x-esign-kiosk", key.as_str())]).await;
    assert_eq!(cfg.body["templates"].as_array().unwrap().len(), 1);
}

// Layouts → forms

#[tokio::test]
async fn starter_layout_endpoint_maps_the_form_and_its_rows() {
    let repo = test_repo().await;
    ensure_templates(&repo).await.unwrap();
    let t = load_template(&repo, "timesheet").await.unwrap().unwrap();
    let r = send(&repo, "POST", &format!("/api/esign/templates/{}/layout", t.id), Some(json!({"name": "Crew entry", "binding": {"mode": "append_row", "section": "entries", "period": "week", "identity": "pin", "signature_required": true}})), &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["binding"]["esign"]["mode"], json!("append_row"));
    assert_eq!(r.body["binding"]["esign"]["section"], json!("entries"));
    let id = r.body["layout"]["id"].as_str().unwrap().to_string();
    let l = repo.get_layout(&id).await.unwrap().unwrap();
    let mapped: Vec<String> = l.widgets.iter().filter_map(|w| w.props.get("data_field_id").and_then(Value::as_str).map(str::to_string)).collect();
    for k in ["r.time_in", "r.time_out", "$code", "$pin"] { assert!(mapped.contains(&k.to_string()), "{k} missing from {mapped:?}"); }
    assert!(!mapped.contains(&"f.week_start".to_string()), "the period fills the week, so no widget for it");
    // Without a binding object: a new form per submission.
    let r2 = send(&repo, "POST", &format!("/api/esign/templates/{}/layout", t.id), Some(json!({})), &[]).await;
    assert_eq!(r2.status, StatusCode::OK, "{:?}", r2.body);
    assert_eq!(r2.body["binding"]["esign"]["mode"], json!("entry"));
}

pub(super) async fn publish_bound_layout(repo: &ClientRepository, template: &str, binding: Value) -> (String, i64) {
    ensure_templates(repo).await.unwrap();
    let t = load_template(repo, template).await.unwrap().unwrap();
    let mut b: layout::EsignBinding = serde_json::from_value(json!({"template_id": t.id})).unwrap();
    for (k, v) in binding.as_object().unwrap() {
        let mut bv = serde_json::to_value(&b).unwrap();
        bv[k] = v.clone();
        b = serde_json::from_value(bv).unwrap();
    }
    let b = b.clean(repo).await.unwrap();
    let layout_id = Uuid::new_v4().to_string();
    let mut l: crate::models::Layout = serde_json::from_value(layout::starter_layout(&t.def, &b, &layout_id, "Entry")).unwrap();
    // Even if an admin maps the PIN by hand and forgets to hide it, publish masks it.
    for w in l.widgets.iter_mut() { if let Some(o) = w.props.as_object_mut() { o.remove("masked"); } }
    repo.save_layout(&l).await.unwrap();
    crate::interactive_data::set_binding(repo, &layout_id, &crate::interactive_data::LayoutBinding { esign: Some(b), ..Default::default() }).await.unwrap();
    let warnings = crate::interactive_data::attach_data_capture(repo, &mut l).await.unwrap();
    let cap = l.data_capture.clone().expect("capture pinned");
    assert_eq!(cap["kind"], json!("esign"), "{warnings:?}");
    for w in &l.widgets {
        if w.props.get("data_field_id") == Some(&json!("$pin")) { assert_eq!(w.props["masked"], json!(true), "published PIN boxes are masked"); }
    }
    let rev = repo.publish_layout_revision(&l, Some("tester")).await.unwrap().revision;
    (layout_id, rev)
}

pub(super) fn entry(layout_id: &str, rev: i64, client: &str, at: &str, values: Value) -> crate::interactive_data::SubmitPayload {
    crate::interactive_data::SubmitPayload {
        id: Uuid::new_v4().to_string(), client_id: client.into(), display_index: Some(0), layout_id: layout_id.into(), layout_revision: Some(rev),
        values: values.as_object().cloned().unwrap(), collected_at: Some(at.into()), consent: None, session_id: None, widget_values: Default::default(),
    }
}

pub(super) async fn submit_entry(repo: &ClientRepository, p: &crate::interactive_data::SubmitPayload) -> Result<(bool, Value), (StatusCode, Value)> {
    let clone = crate::interactive_data::SubmitPayload { widget_values: p.widget_values.clone(), id: p.id.clone(), client_id: p.client_id.clone(), display_index: p.display_index, layout_id: p.layout_id.clone(), layout_revision: p.layout_revision, values: p.values.clone(), collected_at: p.collected_at.clone(), consent: p.consent, session_id: p.session_id.clone() };
    match crate::interactive_data::submit_record(repo, clone, true, Some("10.0.0.9")).await {
        Ok(crate::interactive_data::SubmitOutcome::Saved(v)) => Ok((true, v)),
        Ok(crate::interactive_data::SubmitOutcome::Duplicate(v)) => Ok((false, v)),
        Err(r) => {
            let status = r.status();
            let bytes = to_bytes(r.into_body(), 1 << 20).await.unwrap();
            Err((status, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
        }
    }
}

#[tokio::test]
async fn layout_rows_build_a_weekly_draft_idempotently_and_sign_at_the_kiosk() {
    let repo = test_repo().await;
    let (key, token) = setup(&repo).await;
    let (layout_id, rev) = publish_bound_layout(&repo, "timesheet", json!({"mode": "append_row", "section": "entries", "period": "week", "identity": "pin"})).await;
    let row = |time_in: &str, time_out: &str| json!({"$code": "E100", "$pin": "4821", "r.time_in": time_in, "r.time_out": time_out, "r.break_min": 30, "r.task": "WO-77"});
    // Tuesday and Wednesday of the week starting Monday 2026-11-23.
    let first = entry(&layout_id, rev, "display-1", "2026-11-24T14:00:00Z", row("07:00", "15:30"));
    let (saved, v) = submit_entry(&repo, &first).await.expect("first row");
    assert!(saved);
    let draft_id = v["draft_id"].as_str().unwrap().to_string();
    assert_eq!(v["period"], json!("2026-11-23"));
    let second = entry(&layout_id, rev, "display-1", "2026-11-25T14:00:00Z", row("08:00", "12:00"));
    let (_, v2) = submit_entry(&repo, &second).await.expect("second row");
    assert_eq!(v2["draft_id"], json!(draft_id), "same person, same week: same draft");
    assert_eq!(v2["row"], json!(2));
    // Offline replay of the first entry: reported as a duplicate, nothing added.
    let (saved, dup) = submit_entry(&repo, &first).await.expect("replay");
    assert!(!saved);
    assert_eq!(dup["status"], json!("duplicate"));
    assert_eq!(dup["draft_id"], json!(draft_id));
    let d = send(&repo, "GET", &format!("/api/esign/drafts/{draft_id}"), None, &[]).await;
    assert_eq!(d.body["values"]["sections"]["entries"].as_array().unwrap().len(), 2);
    assert_eq!(d.body["values"]["fields"]["week_start"], json!("2026-11-23"), "the period fills Week starting");
    assert_eq!(d.body["values"]["sections"]["entries"][0]["date"], json!("2026-11-24"), "the row date is the day of the entry");
    assert_eq!(d.body["data"]["fields"]["total_hours"], json!(11.5), "recomputed on the server: 8 + 3.5");
    assert_eq!(d.body["entries"].as_array().unwrap().len(), 2);
    assert!(d.body["missing"].as_array().unwrap().is_empty(), "{:?}", d.body["missing"]);
    // Next week: a new draft.
    let (_, v3) = submit_entry(&repo, &entry(&layout_id, rev, "display-1", "2026-12-01T14:00:00Z", row("07:00", "09:00"))).await.unwrap();
    assert_ne!(v3["draft_id"], json!(draft_id));

    // Validation errors come back under the layout's keys; nothing is stored.
    let (code, body) = submit_entry(&repo, &entry(&layout_id, rev, "display-1", "2026-11-24T15:00:00Z", row("25:00", "15:30"))).await.unwrap_err();
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["errors"][0]["key"], json!("r.time_in"), "{body:?}");
    let mut wrong = row("07:00", "08:00");
    wrong["$pin"] = json!("1111");
    let (code, body) = submit_entry(&repo, &entry(&layout_id, rev, "display-1", "2026-11-24T15:00:00Z", wrong)).await.unwrap_err();
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "a wrong PIN is final for the offline spool, not retried");
    assert_eq!(body["errors"][0]["key"], json!("$pin"));
    let mut nocode = row("07:00", "08:00");
    nocode.as_object_mut().unwrap().remove("$code");
    assert_eq!(submit_entry(&repo, &entry(&layout_id, rev, "display-1", "2026-11-24T15:00:00Z", nocode)).await.unwrap_err().1["errors"][0]["key"], json!("$code"));
    let d = send(&repo, "GET", &format!("/api/esign/drafts/{draft_id}"), None, &[]).await;
    assert_eq!(d.body["values"]["sections"]["entries"].as_array().unwrap().len(), 2);
    // The PIN is never stored with the entry.
    let stored = q(&repo, "SELECT values_json FROM esign_layout_entries", &[]).await.unwrap();
    assert!(stored.iter().all(|r| !r[0].s().contains("4821") && !r[0].s().contains("$code")));

    // Kiosk: My drafts, then sign it (the draft is marked signed in the same step).
    let h = [("x-esign-kiosk", key.as_str()), ("x-esign-session", token.as_str())];
    let mine = send(&repo, "GET", "/api/esign/kiosk/drafts", None, &h).await;
    assert_eq!(mine.body["drafts"].as_array().unwrap().len(), 2);
    let kd = send(&repo, "GET", &format!("/api/esign/kiosk/drafts/{draft_id}"), None, &h).await;
    assert_eq!(kd.status, StatusCode::OK);
    assert!(kd.body.get("entries").is_none());
    let stale = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"draft_id": draft_id, "draft_version": kd.body["version"].as_i64().unwrap() - 1, "template_id": kd.body["template"]["id"], "values": kd.body["values"], "signature": drawn(), "consent": true})), &h).await;
    assert_eq!(stale.status, StatusCode::CONFLICT, "rows arrived after the signer opened the draft: reload first");
    let signed = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"draft_id": draft_id, "draft_version": kd.body["version"], "template_id": kd.body["template"]["id"], "values": kd.body["values"], "signature": drawn(), "consent": true})), &h).await;
    assert_eq!(signed.status, StatusCode::OK, "{:?}", signed.body);
    assert_eq!(signed.body["data"]["fields"]["total_hours"], json!(11.5));
    let doc = signed.body["document_id"].as_str().unwrap().to_string();
    let after = send(&repo, "GET", &format!("/api/esign/drafts/{draft_id}"), None, &[]).await;
    assert_eq!(after.body["status"], json!("signed"));
    assert_eq!(after.body["document_id"], json!(doc));
    let again = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"draft_id": draft_id, "values": kd.body["values"], "signature": drawn(), "consent": true})), &h).await;
    assert_eq!(again.status, StatusCode::CONFLICT, "a draft is signed once");
    let pdf = send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/pdf"), None, &[]).await;
    assert!(String::from_utf8_lossy(&pdf.bytes).contains("interactive layout"), "the audit page says where the data came from");
    // A row for the now-signed week starts a fresh draft instead of changing the signed one.
    let (_, v4) = submit_entry(&repo, &entry(&layout_id, rev, "display-1", "2026-11-26T14:00:00Z", row("07:00", "09:00"))).await.unwrap();
    assert_ne!(v4["draft_id"], json!(draft_id));
    // Someone else's draft cannot be signed from this session.
    let grace = send(&repo, "POST", "/api/esign/kiosk/identify", Some(json!({"code": "E200", "pin": "7395"})), &[("x-esign-kiosk", key.as_str())]).await;
    let gt = grace.body["token"].as_str().unwrap().to_string();
    let other = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"draft_id": v4["draft_id"], "values": kd.body["values"], "signature": drawn(), "consent": true})), &[("x-esign-kiosk", key.as_str()), ("x-esign-session", gt.as_str())]).await;
    assert_eq!(other.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn anonymous_entries_without_signature_are_sealed_once() {
    let repo = test_repo().await;
    setup(&repo).await;
    let (layout_id, rev) = publish_bound_layout(&repo, "requisition", json!({"mode": "entry", "section": "items", "identity": "anonymous", "signature_required": false})).await;
    let p = entry(&layout_id, rev, "lobby-1", "2026-12-08T14:00:00Z", json!({"f.department": "Front desk", "r.description": "Printer paper", "r.link": "https://supplier.example/paper", "r.qty": 3, "r.unit_price": 12.49, "f.tax_rate": 7}));
    let (saved, v) = submit_entry(&repo, &p).await.expect("sealed");
    assert!(saved);
    let doc = v["document_id"].as_str().unwrap().to_string();
    let (saved, again) = submit_entry(&repo, &p).await.expect("replay");
    assert!(!saved);
    assert_eq!(again["document_id"], json!(doc));
    let docs = send(&repo, "GET", "/api/esign/documents", None, &[]).await;
    assert_eq!(docs.body["documents"].as_array().unwrap().len(), 1, "a replay never makes a second document");
    let d = send(&repo, "GET", &format!("/api/esign/documents/{doc}"), None, &[]).await;
    assert_eq!(d.body["revisions"][0]["data"]["fields"]["grand_total"], json!(40.09), "3 × 12.49 + 7 % tax, computed on the server");
    let ver = send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/verify"), None, &[]).await;
    assert_eq!(ver.body["valid"], json!(true));
    let pdf = send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/pdf"), None, &[]).await;
    let text = String::from_utf8_lossy(&pdf.bytes).to_string();
    assert!(text.contains("NO SIGNATURE REQUIRED") && text.contains("Anonymous"));
    // Required values are enforced when sealing at once.
    let (code, body) = submit_entry(&repo, &entry(&layout_id, rev, "lobby-1", "2026-12-08T14:00:00Z", json!({"r.description": "Pens", "r.qty": 1, "r.unit_price": 2}))).await.unwrap_err();
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["errors"][0]["key"], json!("f.department"), "{body:?}");
    // The system signer is not listed and cannot sign in.
    let signers = send(&repo, "GET", "/api/esign/signers", None, &[]).await;
    assert!(signers.body["signers"].as_array().unwrap().iter().all(|s| s["id"] != json!(ANONYMOUS_SIGNER_ID)));
}

#[tokio::test]
async fn kiosk_identity_groups_finalize_discard_and_gate() {
    let repo = test_repo().await;
    let (key, token) = setup(&repo).await;
    let kid = send(&repo, "GET", "/api/esign/kiosks", None, &[]).await.body["kiosks"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(send(&repo, "PUT", &format!("/api/esign/kiosks/{kid}"), Some(json!({"client_id": "display-2"})), &[]).await.status, StatusCode::OK);
    let (layout_id, rev) = publish_bound_layout(&repo, "timesheet", json!({"mode": "append_row", "period": "week", "identity": "kiosk", "signature_required": false})).await;
    let now_s = Utc::now().to_rfc3339();
    // Ada is signed in at the kiosk linked to display-2.
    let (_, v) = submit_entry(&repo, &entry(&layout_id, rev, "display-2", &now_s, json!({"r.time_in": "07:00", "r.time_out": "11:00"}))).await.expect("kiosk identity");
    let draft = v["draft_id"].as_str().unwrap().to_string();
    let d = send(&repo, "GET", &format!("/api/esign/drafts/{draft}"), None, &[]).await;
    assert_eq!(d.body["signer"]["code"], json!("E100"));
    assert_eq!(d.body["signature_required"], json!(false));
    // Another display has no kiosk: it needs code + PIN.
    let (code, _) = submit_entry(&repo, &entry(&layout_id, rev, "display-3", &now_s, json!({"r.time_in": "07:00", "r.time_out": "11:00"}))).await.unwrap_err();
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    // After sign-out, entries made later are refused; entries collected earlier (offline) still count.
    let h = [("x-esign-kiosk", key.as_str()), ("x-esign-session", token.as_str())];
    send(&repo, "POST", "/api/esign/kiosk/logout", Some(json!({})), &h).await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let later = (Utc::now() + chrono::Duration::seconds(30)).to_rfc3339();
    assert!(submit_entry(&repo, &entry(&layout_id, rev, "display-2", &later, json!({"r.time_in": "12:00", "r.time_out": "13:00"}))).await.is_err());
    let (_, v2) = submit_entry(&repo, &entry(&layout_id, rev, "display-2", &now_s, json!({"r.time_in": "12:00", "r.time_out": "13:00"}))).await.expect("collected while signed in");
    assert_eq!(v2["draft_id"], json!(draft));

    // No signature needed: the admin finalizes it.
    let fin = send(&repo, "POST", &format!("/api/esign/drafts/{draft}/finalize"), Some(json!({})), &[]).await;
    assert_eq!(fin.status, StatusCode::OK, "{:?}", fin.body);
    assert_eq!(fin.body["data"]["fields"]["total_hours"], json!(5.0));
    let doc = fin.body["document_id"].as_str().unwrap();
    assert_eq!(send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/verify"), None, &[]).await.body["valid"], json!(true));

    // Discard.
    let (_, v3) = submit_entry(&repo, &entry(&layout_id, rev, "display-2", &now_s, json!({"$code": "E200", "$pin": "7395", "r.time_in": "07:00", "r.time_out": "08:00"}))).await.expect("code + PIN fallback");
    let d3 = v3["draft_id"].as_str().unwrap();
    assert_eq!(send(&repo, "POST", &format!("/api/esign/drafts/{d3}/discard"), Some(json!({})), &[]).await.status, StatusCode::OK);
    assert_eq!(send(&repo, "POST", &format!("/api/esign/drafts/{d3}/discard"), Some(json!({})), &[]).await.status, StatusCode::NOT_FOUND);
    let open = send(&repo, "GET", "/api/esign/drafts", None, &[]).await;
    assert!(open.body["drafts"].as_array().unwrap().is_empty(), "{:?}", open.body);
    let all = send(&repo, "GET", "/api/esign/drafts?status=all", None, &[]).await;
    assert_eq!(all.body["drafts"].as_array().unwrap().len(), 2);

    // Signer groups: only listed people may fill in or sign the form.
    let t = load_template(&repo, "requisition").await.unwrap().unwrap();
    let mut def = t.def.clone();
    def.signer_roles = vec![json!({"key": "signer", "label": "Requested by", "groups": ["Shop"]})];
    assert_eq!(send(&repo, "PUT", &format!("/api/esign/templates/{}", t.id), Some(json!({"definition": def})), &[]).await.status, StatusCode::OK);
    let (gl, grev) = publish_bound_layout(&repo, "requisition", json!({"mode": "entry", "section": "items", "identity": "pin"})).await;
    let body = json!({"$code": "E100", "$pin": "4821", "f.department": "Shop", "r.description": "Gloves", "r.qty": 2, "r.unit_price": 5});
    let (code, err) = submit_entry(&repo, &entry(&gl, grev, "display-9", &now_s, body.clone())).await.unwrap_err();
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(err["error"].as_str().unwrap().contains("not on the list"));
    let ada = send(&repo, "GET", "/api/esign/signers", None, &[]).await.body["signers"].as_array().unwrap().iter().find(|s| s["code"] == json!("E100")).unwrap()["id"].as_str().unwrap().to_string();
    let g = send(&repo, "PATCH", &format!("/api/esign/signers/{ada}"), Some(json!({"groups": ["shop", " Maintenance "]})), &[]).await;
    assert_eq!(g.body["groups"], json!(["shop", "Maintenance"]));
    let (_, ok) = submit_entry(&repo, &entry(&gl, grev, "display-9", &now_s, body)).await.expect("in the group now");
    assert!(ok["draft_id"].is_string(), "signature required: a draft");

    // Add-on off: entries are refused with a retryable status (the display keeps them).
    gate::force_for_test(Some(false));
    let (code, _) = submit_entry(&repo, &entry(&gl, grev, "display-9", &now_s, json!({}))).await.unwrap_err();
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
    gate::force_for_test(None);
}

#[tokio::test]
async fn layout_binding_report_flags_missing_and_unknown_fields() {
    let repo = test_repo().await;
    setup(&repo).await;
    ensure_templates(&repo).await.unwrap();
    let t = load_template(&repo, "requisition").await.unwrap().unwrap();
    let b: layout::EsignBinding = serde_json::from_value(json!({"template_id": "requisition", "mode": "entry", "section": "items", "identity": "pin", "signature_required": false})).unwrap();
    let b = b.clean(&repo).await.unwrap();
    assert_eq!(b.template_id, t.id, "slug is stored as the form id");
    let widgets = vec![("Item".to_string(), Some("r.description".to_string())), ("Old".to_string(), Some("f.gone".to_string())), ("Loose".to_string(), None)];
    let (errors, warnings, _) = layout::report(&repo, &b, &widgets, true).await;
    assert!(errors.iter().any(|e| e.contains("f.gone")), "{errors:?}");
    assert!(errors.iter().any(|e| e.contains("Department")), "required header field without a widget: {errors:?}");
    assert!(errors.iter().any(|e| e.contains("Employee code")), "{errors:?}");
    assert!(warnings.iter().any(|w| w.contains("Loose")));
    let anon_rows: Result<layout::EsignBinding, _> = serde_json::from_value::<layout::EsignBinding>(json!({"template_id": "timesheet", "mode": "append_row", "identity": "anonymous"})).unwrap().clean(&repo).await;
    assert!(anon_rows.is_err(), "rows go to a person's draft, so anonymous is refused");
    gate::force_for_test(Some(false));
    let (errors, _, _) = layout::report(&repo, &b, &[], true).await;
    assert!(errors.iter().any(|e| e.contains("turned off")));
    gate::force_for_test(None);
}

// ── Save vs Publish (template drafts) and signer people ─────────────────────

#[tokio::test]
async fn template_drafts_save_publish_and_hide_new_forms_until_published() {
    let repo = test_repo().await;
    ensure_templates(&repo).await.unwrap();
    let mut def = tpl("requisition");
    def.kind = "tooling".into();
    def.name = "Tool request".into();
    // A new form made in the builder starts hidden with an unpublished marker.
    let r = send(&repo, "POST", "/api/esign/templates", Some(json!({"definition": def, "slug": "tool-request", "unpublished": true})), &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let id = r.body["id"].as_str().unwrap().to_string();
    assert_eq!(r.body["archived"], json!(true));
    assert_eq!(r.body["draft"]["unpublished"], json!(true));
    assert!(list_templates(&repo, false).await.unwrap().iter().all(|t| t.id != id), "kiosks must not be offered an unpublished form");
    // Saving a draft leaves the published version alone.
    let mut d2 = def.clone();
    d2.description = "Work in progress".into();
    let s = send(&repo, "PUT", &format!("/api/esign/templates/{id}/draft"), Some(json!({"definition": d2})), &[]).await;
    assert_eq!(s.status, StatusCode::OK, "{:?}", s.body);
    assert_eq!(s.body["version"], json!(1));
    assert_eq!(s.body["draft"]["definition"]["description"], json!("Work in progress"));
    assert_eq!(s.body["definition"]["description"], json!(def.description));
    let junk = send(&repo, "PUT", &format!("/api/esign/templates/{id}/draft"), Some(json!({"definition": {"nope": 1}})), &[]).await;
    assert_eq!(junk.status, StatusCode::BAD_REQUEST, "{:?}", junk.body);
    // Publish = the normal update; it makes the next version, un-archives, and clears the draft.
    let p = send(&repo, "PUT", &format!("/api/esign/templates/{id}"), Some(json!({"definition": d2, "archived": false})), &[]).await;
    assert_eq!(p.status, StatusCode::OK, "{:?}", p.body);
    assert_eq!(p.body["version"], json!(1), "the first publish of a new form is version 1");
    assert_eq!(p.body["archived"], json!(false));
    assert_eq!(p.body["definition"]["description"], json!("Work in progress"));
    let again = send(&repo, "PUT", &format!("/api/esign/templates/{id}"), Some(json!({"definition": def})), &[]).await;
    assert_eq!(again.body["version"], json!(2), "later publishes make new versions");
    assert!(p.body["draft"].is_null());
    assert!(list_templates(&repo, false).await.unwrap().iter().any(|t| t.id == id));
    // Discarding edits on a published form keeps the form; discarding a never-published form removes it.
    send(&repo, "PUT", &format!("/api/esign/templates/{id}/draft"), Some(json!({"definition": def})), &[]).await;
    let dd = send(&repo, "DELETE", &format!("/api/esign/templates/{id}/draft"), None, &[]).await;
    assert_eq!(dd.body["form_deleted"], json!(false));
    assert!(send(&repo, "GET", &format!("/api/esign/templates/{id}"), None, &[]).await.body["draft"].is_null());
    let mut other = def.clone();
    other.name = "Never published".into();
    let n = send(&repo, "POST", "/api/esign/templates", Some(json!({"definition": other, "slug": "never", "unpublished": true})), &[]).await;
    let nid = n.body["id"].as_str().unwrap().to_string();
    let gone = send(&repo, "DELETE", &format!("/api/esign/templates/{nid}/draft"), None, &[]).await;
    assert_eq!(gone.body["form_deleted"], json!(true));
    assert_eq!(send(&repo, "GET", &format!("/api/esign/templates/{nid}"), None, &[]).await.status, StatusCode::NOT_FOUND);
}

#[test]
fn signer_role_can_name_people_as_well_as_groups() {
    let mut def = tpl("requisition");
    let mk = |code: &str, groups: &[&str]| SignerRow { id: "s".into(), code: code.into(), name: "N".into(), email: None, pin_hash: None, has_card: false, active: true, failed: 0, locked_until: None, groups: groups.iter().map(|g| g.to_string()).collect(), external: false };
    assert!(mk("E1", &[]).may_sign_def(&def), "no restriction: anyone");
    def.signer_roles = vec![json!({"key": "signer", "label": "Signature", "groups": ["Leads"], "people": ["E9"]})];
    assert!(mk("E1", &["leads"]).may_sign_def(&def));
    assert!(mk("e9", &[]).may_sign_def(&def), "named person, any group");
    assert!(!mk("E1", &["Crew"]).may_sign_def(&def));
    def.signer_roles = vec![json!({"key": "signer", "label": "Signature", "people": ["E9"]})];
    assert!(!mk("E1", &["Crew"]).may_sign_def(&def), "people-only form excludes everyone else");
    assert!(def.validate().is_ok());
    def.signer_roles = vec![json!({"key": "signer", "label": "Signature", "people": [""]})];
    assert!(def.validate().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cpu_heavy_work_runs_off_the_async_worker_on_the_server_runtime() {
    // On the multi-threaded runtime off_async uses block_in_place; other tasks keep running meanwhile.
    let ticker = tokio::spawn(async {
        let mut n = 0u32;
        for _ in 0..5 { tokio::time::sleep(std::time::Duration::from_millis(10)).await; n += 1; }
        n
    });
    let digest = super::render::off_async(|| { std::thread::sleep(std::time::Duration::from_millis(120)); seal::sha256_hex(b"pdf") });
    assert_eq!(digest, seal::sha256_hex(b"pdf"));
    assert_eq!(ticker.await.unwrap(), 5);
}

#[tokio::test]
async fn cpu_heavy_work_runs_inline_on_a_current_thread_runtime() {
    assert_eq!(super::render::off_async(|| 41 + 1), 42);
}

#[tokio::test]
async fn sealed_pdfs_are_files_and_pre_017_database_copies_stay_readable() {
    use base64::Engine;
    let repo = test_repo().await;
    let (key, token) = setup(&repo).await;
    let ts = template_id(&repo, &key, "timesheet").await;
    let h = [("x-esign-kiosk", key.as_str()), ("x-esign-session", token.as_str()), ("user-agent", "KioskTest/1.0")];
    let mut values = timesheet_values();
    values["fields"]["total_hours"] = json!(51);
    let ok = send(&repo, "POST", "/api/esign/kiosk/documents", Some(json!({"template_id": ts, "values": values, "signature": drawn(), "consent": true})), &h).await;
    assert_eq!(ok.status, StatusCode::OK, "{:?}", ok.body);
    let doc = ok.body["document_id"].as_str().unwrap().to_string();

    // New revisions: the PDF is a <sha>.pdf file and the row holds only its name.
    let row = q(&repo, "SELECT pdf_path, pdf_b64, pdf_sha256 FROM esign_revisions WHERE document_id = ?1 AND revision = 1", &[DVal::t(&doc)]).await.unwrap();
    let (name, b64, sha) = (row[0][0].text().expect("pdf_path set"), row[0][1].text(), row[0][2].s());
    assert_eq!(name, format!("{sha}.pdf"));
    assert!(b64.is_none(), "no database copy for new revisions");
    let file = super::pdfstore::pdf_dir().join(&name);
    let on_disk = std::fs::read(&file).expect("PDF file written");
    assert_eq!(seal::sha256_hex(&on_disk), sha);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let pdf = send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/pdf"), None, &[]).await;
    assert_eq!(pdf.status, StatusCode::OK);
    assert_eq!(pdf.bytes, on_disk);
    assert_eq!(send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/verify"), None, &[]).await.body["valid"], json!(true));

    // A row as written before 0.1.17 (pdf_b64, no pdf_path) still downloads and verifies.
    x(&repo, "UPDATE esign_revisions SET pdf_b64 = ?1, pdf_path = NULL WHERE document_id = ?2 AND revision = 1",
      &[DVal::t(base64::engine::general_purpose::STANDARD.encode(&on_disk)), DVal::t(&doc)]).await.unwrap();
    std::fs::remove_file(&file).unwrap();
    let legacy = send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/pdf"), None, &[]).await;
    assert_eq!(legacy.status, StatusCode::OK);
    assert_eq!(legacy.bytes, on_disk);
    assert_eq!(send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/verify"), None, &[]).await.body["valid"], json!(true));

    // A missing file shows up as a failed file check, not a crash.
    x(&repo, "UPDATE esign_revisions SET pdf_b64 = NULL, pdf_path = ?1 WHERE document_id = ?2 AND revision = 1", &[DVal::t(&name), DVal::t(&doc)]).await.unwrap();
    let missing = send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/verify"), None, &[]).await;
    assert_eq!(missing.body["valid"], json!(false));
    assert_eq!(missing.body["checks"]["file_hash"], json!(false));
    assert_eq!(send(&repo, "GET", &format!("/api/esign/documents/{doc}/revisions/1/pdf"), None, &[]).await.status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[test]
fn pdf_store_rejects_bad_names() {
    assert!(super::pdfstore::store("../etc/passwd", b"x").is_err());
    assert!(super::pdfstore::load(Some("../../etc/passwd".into()), None).is_err());
    assert!(super::pdfstore::load(Some(format!("{}.pdf", "A".repeat(64))), None).is_err());
}
