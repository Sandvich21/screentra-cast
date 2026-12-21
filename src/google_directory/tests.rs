//! Directory sync, encryption, admin access and the player typeahead.
//! Google itself is a local stand-in; nothing here dials the public API.

use super::client::{
    customer_query, parse_service_account, parse_user_page, pull_users, retry_delay,
    set_endpoints_for_test, sign_jwt, CustomerQuery, DirError, DirectorySource, RawUser, UserPage,
    SCOPE,
};
use super::{
    check_redirect_host, load_settings, open_secret, resolve_directory_fields, save_settings,
    search_people, store_users, sync_now, wrapping_key_mode_is_private, Settings, SEARCH_MAX_LIMIT,
};
use crate::api::ClientRepository;
use crate::interactive_data::{q, x, DVal, FieldSpec};
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use ring::rand::SecureRandom;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

fn user(id: &str, name: &str, email: &str, suspended: bool, archived: bool) -> RawUser {
    RawUser {
        id: id.into(),
        primary_email: email.into(),
        display_name: name.into(),
        department: Some("Front desk".into()),
        org_unit: Some("/Lobby".into()),
        suspended,
        archived,
    }
}

struct Pages(Vec<Vec<RawUser>>);

impl DirectorySource for Pages {
    fn list_page<'a>(
        &'a self,
        page_token: Option<String>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<UserPage, DirError>> + Send + 'a>>
    {
        Box::pin(async move {
            let index = page_token
                .and_then(|t| t.parse::<usize>().ok())
                .unwrap_or(0);
            if index >= self.0.len() {
                return Ok(UserPage {
                    users: vec![],
                    next_page_token: None,
                });
            }
            let next = if index + 1 < self.0.len() {
                Some((index + 1).to_string())
            } else {
                None
            };
            Ok(UserPage {
                users: self.0[index].clone(),
                next_page_token: next,
            })
        })
    }
}

struct Boom;

impl DirectorySource for Boom {
    fn list_page<'a>(
        &'a self,
        page_token: Option<String>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<UserPage, DirError>> + Send + 'a>>
    {
        Box::pin(async move {
            if page_token.is_none() {
                Ok(UserPage {
                    users: vec![user("1", "Ada Lovelace", "ada@example.com", false, false)],
                    next_page_token: Some("next".into()),
                })
            } else {
                Err(DirError {
                    message: "Google directory request failed (500): unavailable".into(),
                    retryable: true,
                    unauthorized: false,
                    retry_after: None,
                })
            }
        })
    }
}

fn field(include_email: bool) -> FieldSpec {
    FieldSpec {
        id: "f1".into(),
        key: "name".into(),
        label: "Name".into(),
        field_type: "directory_person".into(),
        required: true,
        unique: false,
        default: None,
        config: json!({"include_email": include_email, "min_chars": 2}),
        pii: true,
        position: 0,
        added_in_version: 1,
        hidden_in_version: None,
    }
}

#[test]
fn backoff_customer_and_redirect_rules() {
    assert_eq!(retry_delay(0, Some("0")), Duration::from_secs(0));
    assert_eq!(retry_delay(0, Some("90")), Duration::from_secs(60));
    assert_eq!(retry_delay(1, None), Duration::from_millis(400));
    assert!(
        matches!(customer_query(None).unwrap(), CustomerQuery::Customer(c) if c == "my_customer")
    );
    assert!(
        matches!(customer_query(Some("Example.COM")).unwrap(), CustomerQuery::Domain(d) if d == "example.com")
    );
    assert!(
        matches!(customer_query(Some("C0123")).unwrap(), CustomerQuery::Customer(c) if c == "C0123")
    );
    assert!(customer_query(Some("not an email@x")).is_err());
    assert!(check_redirect_host("").is_ok());
    assert!(check_redirect_host("lobby.example.com").is_ok());
    assert!(check_redirect_host("10.1.2.3")
        .unwrap_err()
        .contains("bare IP"));
    assert!(check_redirect_host("https://lobby.example.com/cb").is_err());
}

#[test]
fn suspended_and_archived_users_are_dropped_while_paging() {
    let page = parse_user_page(&json!({
        "users": [
            {"id": "1", "primaryEmail": "ada@example.com", "name": {"fullName": "Ada Lovelace"}, "orgUnitPath": "/Lobby", "organizations": [{"primary": true, "department": "Front desk"}], "suspended": false},
            {"id": "2", "primaryEmail": "bob@example.com", "name": {"fullName": "Bob"}, "suspended": true},
            {"id": "3", "primaryEmail": "cara@example.com", "name": {"fullName": "Cara"}, "archived": true}
        ],
        "nextPageToken": "p2"
    }));
    assert_eq!(page.next_page_token.as_deref(), Some("p2"));
    assert_eq!(page.users.len(), 3);
    assert_eq!(page.users.iter().filter(|u| u.active()).count(), 1);
    assert_eq!(page.users[0].department.as_deref(), Some("Front desk"));
    assert_eq!(page.users[0].org_unit.as_deref(), Some("/Lobby"));
}

#[test]
fn the_saved_key_is_ciphertext_and_the_wrapping_file_is_private() {
    let plain = r#"{"type":"service_account","private_key":"-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----","client_email":"k@x"}"#;
    let sealed = super::seal(plain).unwrap();
    assert!(
        !sealed.contains("PRIVATE KEY"),
        "ciphertext must not contain the PEM"
    );
    assert!(!sealed.contains("private_key"));
    assert_eq!(open_secret(&sealed).unwrap(), plain);
    assert!(wrapping_key_mode_is_private());
}

#[tokio::test]
async fn sync_pages_skips_suspended_users_and_removes_people_google_deleted() {
    let repo = crate::test_db::repo().await;
    let first = Pages(vec![
        vec![
            user("1", "Ada Lovelace", "ada@example.com", false, false),
            user("2", "Bob Suspended", "bob@example.com", true, false),
        ],
        vec![
            user("3", "Cara Archived", "cara@example.com", false, true),
            user("4", "Dee Active", "dee@example.com", false, false),
        ],
    ]);
    let synced = pull_users(&first).await.unwrap();
    assert_eq!(
        synced.iter().map(|u| u.id.as_str()).collect::<Vec<_>>(),
        vec!["1", "4"]
    );
    store_users(&repo, &synced).await.unwrap();
    let names = search_people(&repo, "a", "", "", SEARCH_MAX_LIMIT)
        .await
        .unwrap();
    assert!(names.iter().any(|p| p.name == "Ada Lovelace"));
    assert!(names
        .iter()
        .all(|p| p.name != "Bob Suspended" && p.name != "Cara Archived"));
    // A failed later page must not wipe the list.
    assert!(pull_users(&Boom).await.is_err());
    assert_eq!(
        search_people(&repo, "Ada", "", "", 8).await.unwrap().len(),
        1
    );
    store_users(
        &repo,
        &[user("4", "Dee Active", "dee@example.com", false, false)],
    )
    .await
    .unwrap();
    assert!(search_people(&repo, "Ada", "", "", 8)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        search_people(&repo, "Dee", "", "", 8).await.unwrap().len(),
        1
    );
    let mut values = serde_json::Map::new();
    values.insert("name".into(), json!("Dee Active"));
    let resolved = resolve_directory_fields(&repo, &[field(false)], &values)
        .await
        .unwrap();
    assert_eq!(resolved["name"], json!("Dee Active"));
    values.insert("name".into(), json!("Nobody"));
    let err = resolve_directory_fields(&repo, &[field(false)], &values)
        .await
        .unwrap_err();
    assert!(err[0].message.contains("not in the staff directory"));
    values.insert(
        "name".into(),
        json!({"name": "Dee Active", "email": "dee@example.com"}),
    );
    let with_email = resolve_directory_fields(&repo, &[field(true)], &values)
        .await
        .unwrap();
    assert_eq!(with_email["name"]["email"], json!("dee@example.com"));
}

#[tokio::test]
async fn open_entries_only_fields_save_without_a_directory_sync() {
    let repo = crate::test_db::repo().await;
    let mut open_only = field(false);
    open_only.config = json!({"include_email": false, "sources": "open", "min_chars": 2});
    let mut values = serde_json::Map::new();
    values.insert("name".into(), json!("Pat Visitor"));
    let saved = resolve_directory_fields(&repo, &[open_only], &values)
        .await
        .unwrap();
    assert_eq!(saved["name"], json!("Pat Visitor"));

    let mut both = field(false);
    both.config = json!({"include_email": false, "sources": "both", "min_chars": 2});
    values.insert("name".into(), json!("Pat Visitor"));
    let err = resolve_directory_fields(&repo, &[both], &values)
        .await
        .unwrap_err();
    assert!(
        err[0].message.contains("not in the staff directory")
            || err[0].message.contains("not been synced"),
        "{}",
        err[0].message
    );

    let mut directory = field(false);
    directory.config = json!({"sources": "directory"});
    let err = resolve_directory_fields(&repo, &[directory], &values)
        .await
        .unwrap_err();
    assert!(
        err[0].message.contains("not in the staff directory")
            || err[0].message.contains("not been synced"),
        "{}",
        err[0].message
    );
}

fn generated_json() -> String {
    let path = std::env::temp_dir().join(format!("gdir-sa-{}.pem", uuid::Uuid::new_v4()));
    let status = std::process::Command::new("openssl")
        .args([
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
            "-out",
        ])
        .arg(&path)
        .status()
        .expect("openssl");
    assert!(status.success());
    let pem = std::fs::read_to_string(&path).unwrap();
    json!({"type": "service_account", "client_email": "kiosk@example.iam.gserviceaccount.com", "private_key": pem}).to_string()
}

struct Script {
    mode: AtomicUsize,
    users: AtomicUsize,
    tokens: AtomicUsize,
    saw_scope: AtomicBool,
    saw_subject: AtomicBool,
}

async fn read_http(sock: &mut tokio::net::TcpStream) -> (String, String, String) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = sock.read(&mut tmp).await.unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
            let len = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            while buf.len() < end + 4 + len {
                let n = sock.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let body = String::from_utf8_lossy(&buf[end + 4..end + 4 + len]).to_string();
            let mut parts = head.lines().next().unwrap_or("").split_whitespace();
            return (
                parts.next().unwrap_or("").into(),
                parts.next().unwrap_or("").into(),
                body,
            );
        }
    }
    (String::new(), String::new(), String::new())
}

fn http_json(status: u16, reason: &str, body: &str, extra: &str) -> String {
    format!("HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n{extra}connection: close\r\n\r\n{body}", body.len())
}

#[tokio::test]
async fn the_http_client_pages_backs_off_refreshes_and_a_failed_sync_keeps_people() {
    let _guard = SYNC_TEST.lock().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = Arc::new(Script {
        mode: AtomicUsize::new(0),
        users: AtomicUsize::new(0),
        tokens: AtomicUsize::new(0),
        saw_scope: AtomicBool::new(false),
        saw_subject: AtomicBool::new(false),
    });
    let bg = script.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let script = bg.clone();
            tokio::spawn(async move {
                let (method, path, body) = read_http(&mut sock).await;
                let response = if method == "POST" && path.starts_with("/token") {
                    script.tokens.fetch_add(1, Ordering::SeqCst);
                    if let Some(jwt) = body.split('&').find_map(|p| p.strip_prefix("assertion=")) {
                        let jwt = urlencoding::decode(jwt).unwrap_or_default();
                        if let Some(payload) = jwt.split('.').nth(1) {
                            if let Ok(bytes) = base64::Engine::decode(
                                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                                payload,
                            ) {
                                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                                    if v["scope"] == json!(SCOPE) {
                                        script.saw_scope.store(true, Ordering::SeqCst);
                                    }
                                    if v["sub"] == json!("admin@example.com") {
                                        script.saw_subject.store(true, Ordering::SeqCst);
                                    }
                                }
                            }
                        }
                    }
                    http_json(200, "OK", r#"{"access_token":"tok","expires_in":3600}"#, "")
                } else if path.contains("/users") {
                    let n = script.users.fetch_add(1, Ordering::SeqCst);
                    let mode = script.mode.load(Ordering::SeqCst);
                    if mode == 0 && n == 0 {
                        http_json(
                            429,
                            "Too Many Requests",
                            r#"{"error":{"message":"rate limit"}}"#,
                            "retry-after: 0\r\n",
                        )
                    } else if mode == 0 && n == 1 {
                        http_json(
                            401,
                            "Unauthorized",
                            r#"{"error":{"message":"expired"}}"#,
                            "",
                        )
                    } else if mode == 0 && n == 2 {
                        http_json(
                            200,
                            "OK",
                            r#"{"users":[{"id":"1","primaryEmail":"ada@example.com","name":{"fullName":"Ada Lovelace"},"suspended":false},{"id":"2","primaryEmail":"bob@example.com","name":{"fullName":"Bob"},"suspended":true}],"nextPageToken":"p2"}"#,
                            "",
                        )
                    } else if mode == 0 {
                        http_json(
                            200,
                            "OK",
                            r#"{"users":[{"id":"4","primaryEmail":"dee@example.com","name":{"fullName":"Dee Active"},"archived":false}]}"#,
                            "",
                        )
                    } else if mode == 1 && !path.contains("pageToken=p2") {
                        http_json(
                            200,
                            "OK",
                            r#"{"users":[{"id":"1","primaryEmail":"ada@example.com","name":{"fullName":"Ada Lovelace"}}],"nextPageToken":"p2"}"#,
                            "",
                        )
                    } else if mode == 1 {
                        http_json(500, "Error", r#"{"error":{"message":"unavailable"}}"#, "")
                    } else {
                        http_json(
                            200,
                            "OK",
                            r#"{"users":[{"id":"4","primaryEmail":"dee@example.com","name":{"fullName":"Dee Active"}}]}"#,
                            "",
                        )
                    }
                } else {
                    http_json(404, "Not Found", "{}", "")
                };
                let _ = sock.write_all(response.as_bytes()).await;
            });
        }
    });
    set_endpoints_for_test(Some((
        format!("http://127.0.0.1:{port}/token"),
        format!("http://127.0.0.1:{port}/admin/directory/v1"),
    )));
    let repo = crate::test_db::repo().await;
    let json_key = generated_json();
    let account = parse_service_account(&json_key).unwrap();
    let jwt = sign_jwt(
        &account,
        "admin@example.com",
        &format!("http://127.0.0.1:{port}/token"),
    )
    .unwrap();
    assert!(jwt.split('.').count() == 3);
    let mut settings = Settings::empty();
    settings.admin_email = Some("admin@example.com".into());
    settings.key_ciphertext = Some(super::seal(&json_key).unwrap());
    settings.client_email = Some(account.client_email);
    save_settings(&repo, &settings).await.unwrap();
    let cipher = q(
        &repo,
        "SELECT key_ciphertext FROM google_directory_settings WHERE id = 'default'",
        &[],
    )
    .await
    .unwrap()[0][0]
        .s();
    assert!(!cipher.contains("PRIVATE KEY") && !cipher.contains("private_key"));
    assert!(open_secret(&cipher).unwrap().contains("service_account"));
    let count = sync_now(&repo).await.expect("first sync");
    assert_eq!(count, 2, "suspended Bob is not stored");
    assert!(script.saw_scope.load(Ordering::SeqCst) && script.saw_subject.load(Ordering::SeqCst));
    assert!(
        script.tokens.load(Ordering::SeqCst) >= 2,
        "a 401 refreshes the access token"
    );
    script.mode.store(1, Ordering::SeqCst);
    script.users.store(0, Ordering::SeqCst);
    assert!(sync_now(&repo).await.is_err());
    assert_eq!(
        search_people(&repo, "Ada", "", "", 8).await.unwrap().len(),
        1,
        "a failed sync does not delete anyone"
    );
    script.mode.store(2, Ordering::SeqCst);
    script.users.store(0, Ordering::SeqCst);
    assert_eq!(sync_now(&repo).await.unwrap(), 1);
    assert!(search_people(&repo, "Ada", "", "", 8)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        search_people(&repo, "Dee", "", "", 8).await.unwrap()[0].email,
        "dee@example.com"
    );
    let stored = load_settings(&repo).await.unwrap();
    assert_eq!(stored.last_sync_status.as_deref(), Some("ok"));
    assert_eq!(stored.last_sync_count, Some(1));
    set_endpoints_for_test(None);
}

static SYNC_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static AUTH_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn pin_test_auth() {
    static PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    let path = PATH.get_or_init(|| {
        let path = std::env::temp_dir().join(format!("screentra-test-signing-{}.key", std::process::id()));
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
    x(repo, "INSERT INTO users (id, username, display_name, role, password_hash, active, created_at, updated_at) VALUES (?1, ?2, ?2, ?3, 'x', true, ?4, ?4)", &[DVal::t(username), DVal::t(username), DVal::t(role), DVal::t(&now)]).await.unwrap();
    x(
        repo,
        "INSERT INTO sessions (token, username, expires_at, revoked) VALUES (?1, ?2, ?3, false)",
        &[
            DVal::t(&token),
            DVal::t(username),
            DVal::i(chrono::Utc::now().timestamp() + 3600),
        ],
    )
    .await
    .unwrap();
    token
}

async fn http(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if token.is_some() || body.is_some() {
        req = req.header("content-type", "application/json");
    }
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let res = app
        .clone()
        .oneshot(
            req.body(Body::from(body.unwrap_or("").to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn settings_are_admin_only_and_the_key_is_never_returned() {
    let _guard = AUTH_TEST.lock().await;
    pin_test_auth();
    // Build the router first so the token-signing key file exists, then sign with that same key.
    let state = crate::test_db::runtime_state().await;
    let _app = crate::api::router(state.clone());
    let repo = state.client_repository();
    let admin = session(&repo, "ada.admin", "admin").await;
    let viewer = session(&repo, "vera.viewer", "viewer").await;
    let app = crate::api::router(state);
    let (status, _) = http(&app, "GET", "/api/google-directory", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = http(&app, "GET", "/api/google-directory", Some(&viewer), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = http(
        &app,
        "PUT",
        "/api/google-directory",
        Some(&viewer),
        Some(r#"{"admin_email":"admin@example.com"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let json_key = generated_json();
    let body = json!({"admin_email": "admin@example.com", "customer": "example.com", "sync_interval_secs": 900, "service_account_json": json_key, "oauth_client_id": "client", "oauth_client_secret": "super-secret", "oauth_redirect_host": "lobby.example.com"}).to_string();
    let (status, saved) = http(
        &app,
        "PUT",
        "/api/google-directory",
        Some(&admin),
        Some(&body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let text = saved.to_string();
    assert!(
        !text.contains("PRIVATE KEY")
            && !text.contains("private_key")
            && !text.contains("super-secret")
    );
    assert_eq!(saved["configured"], json!(true));
    assert_eq!(
        saved["client_email"],
        json!("kiosk@example.iam.gserviceaccount.com")
    );
    assert_eq!(saved["oauth"]["implemented"], json!(false));
    assert_eq!(saved["oauth"]["client_secret_set"], json!(true));
    assert!(saved["oauth"]["note"]
        .as_str()
        .unwrap_or("")
        .contains("HTTPS"));
    let (status, again) = http(&app, "GET", "/api/google-directory", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!again.to_string().contains("super-secret"));
    let (status, bad) = http(
        &app,
        "PUT",
        "/api/google-directory",
        Some(&admin),
        Some(r#"{"oauth_redirect_host":"192.168.1.9"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(bad["error"].as_str().unwrap_or("").contains("bare IP"));
}

#[tokio::test]
async fn typeahead_requires_an_adopted_client_and_does_not_dump_the_directory() {
    let _guard = AUTH_TEST.lock().await;
    pin_test_auth();
    let state = crate::test_db::runtime_state().await;
    let _app = crate::api::router(state.clone());
    let repo = state.client_repository();
    let auth = crate::auth::AuthState::from_env();
    x(&repo, "INSERT INTO clients (id, name, address, role, last_seen, enrolled, is_virtual) VALUES ('kiosk-1', 'Lobby', '127.0.0.1', 'player', '2026-12-14T00:00:00Z', true, false)", &[]).await.unwrap();
    x(&repo, "INSERT INTO clients (id, name, address, role, last_seen, enrolled, is_virtual) VALUES ('kiosk-2', 'Hall', '127.0.0.1', 'player', '2026-12-14T00:00:00Z', false, false)", &[]).await.unwrap();
    store_users(
        &repo,
        &[
            user("1", "Ada Lovelace", "ada@example.com", false, false),
            user("4", "Dee Active", "dee@example.com", false, false),
            user("5", "Dana Other", "dana@example.com", false, false),
        ],
    )
    .await
    .unwrap();
    let app = crate::api::router(state);
    let cap = auth.issue_player_capability("kiosk-1", 0);
    let stranger = auth.issue_player_capability("kiosk-2", 0);
    let (status, _) = http(
        &app,
        "GET",
        "/api/directory/search?client_id=kiosk-1&q=Ada",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = http_cap(
        &app,
        "/api/directory/search?client_id=kiosk-2&q=Ada",
        &stranger,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = http_cap(&app, "/api/directory/search?client_id=kiosk-1&q=A", &cap).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["matches"].as_array().unwrap().len(),
        0,
        "one character must not return anyone"
    );
    let (status, body) = http_cap(&app, "/api/directory/search?client_id=kiosk-1&q=Ad&limit=1&include_email=1&fill=email,department", &cap).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let matches = body["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["name"], json!("Ada Lovelace"));
    assert_eq!(matches[0]["source"], json!("directory"));
    assert!(
        matches[0].get("email").is_none(),
        "a request cannot ask for email the form did not map"
    );
    assert!(matches[0].get("department").is_none());
    let (status, body) = http_cap(
        &app,
        "/api/directory/search?client_id=kiosk-1&q=a&limit=10",
        &cap,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["matches"].as_array().unwrap().len() <= SEARCH_MAX_LIMIT as usize);
    assert!(
        body["matches"].as_array().unwrap().len() < 3
            || body["matches"]
                .as_array()
                .unwrap()
                .iter()
                .all(|m| m.get("google_id").is_none())
    );
}

#[test]
fn a_name_only_form_does_not_ask_for_email_or_department() {
    let name_only = json!({
        "data_capture": {"table_id": "sign-out", "fields": [
            {"key": "name", "type": "directory_person", "config": {"include_email": false, "sources": "directory", "min_chars": 2}}
        ]},
        "widgets": [{"id": "w1", "widget_type": "directory-person", "props": {"label": "Name", "data_field_id": "f1"}}]
    });
    let policy = super::policy_from_snapshot(&name_only, Some("name"));
    assert!(!policy.fills.email && !policy.fills.department);
    assert_eq!(policy.sources, "directory");
    let mapped = json!({
        "data_capture": {"table_id": "sign-out", "fields": [
            {"key": "name", "type": "directory_person", "config": {"include_email": false, "sources": "both", "open_table_id": "sign-in", "open_name_key": "visitor", "min_chars": 3}},
            {"key": "mail", "type": "email", "config": {"fill_from": "email"}},
            {"key": "dept", "type": "text", "config": {"fill_from": "department"}}
        ]}
    });
    let policy = super::policy_from_snapshot(&mapped, Some("name"));
    assert!(policy.fills.email && policy.fills.department);
    assert_eq!(policy.sources, "both");
    assert_eq!(policy.min_chars, 3);
    assert_eq!(policy.open_table_id.as_deref(), Some("sign-in"));
    let bare = super::Suggestion {
        name: "Ada Lovelace".into(),
        source: "directory",
        email: Some("ada@example.com".into()),
        department: Some("Lobby".into()),
        record_id: None,
    };
    let json = bare.to_json(super::Fills {
        email: false,
        department: false,
    });
    assert!(json.get("email").is_none() && json.get("department").is_none());
    assert_eq!(json["source"], json!("directory"));
}

#[tokio::test]
async fn open_entries_are_a_second_source_and_can_be_closed() {
    let repo = crate::test_db::repo().await;
    let now = chrono::Utc::now().to_rfc3339();
    let yesterday = (chrono::Utc::now() - chrono::Duration::hours(30)).to_rfc3339();
    x(&repo, "INSERT INTO data_tables (id, slug, name, schema_version, pii_level, consent_version, source, created_at, updated_at) VALUES ('sign-in', 'sign-in', 'Sign in', 1, 'personal', 0, 'admin', ?1, ?1)", &[DVal::t(&now)]).await.unwrap();
    for (id, key, label, ty) in [
        ("f-name", "visitor", "Visitor", "text"),
        ("f-mail", "email", "Email", "email"),
        ("f-dept", "department", "Department", "text"),
    ] {
        x(&repo, "INSERT INTO data_fields (id, table_id, field_key, label, field_type, required, is_unique, config_json, pii, position, added_in_version) VALUES (?1, 'sign-in', ?2, ?3, ?4, 0, 0, '{}', 0, 0, 1)", &[DVal::t(id), DVal::t(key), DVal::t(label), DVal::t(ty)]).await.unwrap();
    }
    let open =
        json!({"visitor": "Pat Visitor", "email": "pat@guest.example", "department": "Sales"})
            .to_string();
    let closed = json!({"visitor": "Pat Already", "email": "gone@guest.example"}).to_string();
    let old = json!({"visitor": "Pat Yesterday"}).to_string();
    x(&repo, "INSERT INTO data_records (id, table_id, schema_version, values_json, collected_at, received_at, source, verified) VALUES ('11111111-1111-1111-1111-111111111111', 'sign-in', 1, ?1, ?2, ?2, 'player', 1)", &[DVal::t(&open), DVal::t(&now)]).await.unwrap();
    x(&repo, "INSERT INTO data_records (id, table_id, schema_version, values_json, collected_at, received_at, source, verified, closed_at) VALUES ('22222222-2222-2222-2222-222222222222', 'sign-in', 1, ?1, ?2, ?2, 'player', 1, ?2)", &[DVal::t(&closed), DVal::t(&now)]).await.unwrap();
    x(&repo, "INSERT INTO data_records (id, table_id, schema_version, values_json, collected_at, received_at, source, verified) VALUES ('33333333-3333-3333-3333-333333333333', 'sign-in', 1, ?1, ?2, ?2, 'player', 1)", &[DVal::t(&old), DVal::t(&yesterday)]).await.unwrap();
    let policy = super::LookupPolicy {
        sources: "open".into(),
        fills: super::Fills {
            email: true,
            department: true,
        },
        department: String::new(),
        org_unit: String::new(),
        min_chars: 2,
        open_table_id: Some("sign-in".into()),
        open_name_key: "visitor".into(),
        close_open: true,
        include_email: false,
        table: None,
    };
    let found = super::suggest(&repo, &policy, "Pat", 8).await.unwrap();
    assert_eq!(found.len(), 1, "closed and yesterday entries stay out");
    assert_eq!(found[0].source, "open");
    assert_eq!(found[0].name, "Pat Visitor");
    let body = found[0].to_json(policy.fills);
    assert_eq!(body["email"], json!("pat@guest.example"));
    assert_eq!(body["department"], json!("Sales"));
    assert_eq!(
        body["record_id"],
        json!("11111111-1111-1111-1111-111111111111")
    );
    let hidden = found[0].to_json(super::Fills {
        email: false,
        department: false,
    });
    assert!(
        hidden.get("email").is_none() && hidden.get("department").is_none(),
        "unmapped attributes are omitted"
    );
    // Directory sync is not configured; an open-only field still matches.
    assert!(super::search_people(&repo, "Pat", "", "", 8)
        .await
        .unwrap()
        .is_empty());
    let both = super::LookupPolicy {
        sources: "both".into(),
        ..policy.clone()
    };
    store_users(
        &repo,
        &[user(
            "9",
            "Pat Staff",
            "pat.staff@example.com",
            false,
            false,
        )],
    )
    .await
    .unwrap();
    let mixed = super::suggest(&repo, &both, "Pat", 8).await.unwrap();
    let sources: Vec<_> = mixed.iter().map(|s| s.source).collect();
    assert!(sources.contains(&"directory") && sources.contains(&"open"));
    let fields = vec![field_open()];
    let mut values = serde_json::Map::new();
    values.insert("name".into(), json!("Pat Visitor"));
    assert!(super::close_open_entry(
        &repo,
        &fields,
        "sign-out",
        "11111111-1111-1111-1111-111111111111",
        &values
    )
    .await
    .unwrap());
    assert!(super::suggest(&repo, &policy, "Pat V", 8)
        .await
        .unwrap()
        .is_empty());
}

fn field_open() -> FieldSpec {
    let mut spec = field(false);
    spec.config = json!({"sources": "both", "close_open": true, "open_table_id": "sign-in", "open_name_key": "visitor", "include_email": false});
    spec
}

#[tokio::test]
async fn dropdown_options_follow_the_live_saved_layout_and_preview_requires_editor_auth() {
    let _guard = AUTH_TEST.lock().await;
    pin_test_auth();
    let state = crate::test_db::runtime_state().await;
    let repo = state.client_repository();
    let auth = crate::auth::AuthState::from_env();
    x(
        &repo,
        "INSERT INTO clients (id, name, address, role, last_seen, enrolled, is_virtual) VALUES ('kiosk-1', 'Lobby', '127.0.0.1', 'player', '2026-12-14T00:00:00Z', true, false)",
        &[],
    )
    .await
    .unwrap();
    let (table, _) = crate::interactive_data::create_table(
        &repo,
        crate::interactive_data::NewTable {
            name: "LaptopNumber Directory",
            description: None,
            fields: vec![crate::interactive_data::FieldInput {
                label: Some("Laptop number".into()),
                field_type: Some("text".into()),
                key: Some("laptop_number".into()),
                ..Default::default()
            }],
            source: "test",
            template_id: None,
            pii_level: None,
            slug: None,
            id: None,
            kind: "directory",
            key_field: Some("laptop_number"),
        },
        Some("ada"),
    )
    .await
    .unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    for (id, number) in [
        ("11111111-1111-1111-1111-111111111111", "2"),
        ("22222222-2222-2222-2222-222222222222", "3"),
    ] {
        let values = json!({"laptop_number": number}).to_string();
        x(
            &repo,
            "INSERT INTO data_records (id, table_id, schema_version, values_json, collected_at, received_at, source, verified) VALUES (?1, ?2, 1, ?3, ?4, ?4, 'admin', 1)",
            &[
                DVal::t(id),
                DVal::t(&table.id),
                DVal::t(&values),
                DVal::t(&now),
            ],
        )
        .await
        .unwrap();
    }

    let layout_id = "checkout-live";
    let unpublished: crate::models::Layout = serde_json::from_value(json!({
        "id": layout_id,
        "name": "Checkout",
        "interactive": true,
        "canvas_orientation": "landscape",
        "widgets": [{
            "id": "title",
            "widget_type": "text",
            "x": 8.0, "y": 4.0, "w": 40.0, "h": 8.0, "z": 1,
            "props": {"content": "Checkout"}
        }]
    }))
    .unwrap();
    repo.save_layout(&unpublished).await.unwrap();
    repo.publish_layout_revision(&unpublished, Some("tester")).await.unwrap();

    let mut live = unpublished.clone();
    live.widgets.push(serde_json::from_value(json!({
        "id": "laptops",
        "widget_type": "dropdown",
        "x": 8.0, "y": 16.0, "w": 30.0, "h": 10.0, "z": 2,
        "props": {
            "label": "Laptop",
            "options_from": "table",
            "options_table_id": table.id,
            "options_value_key": "laptop_number",
            "options_sort": "natural"
        }
    })).unwrap());
    repo.save_layout(&live).await.unwrap();

    let never_published: crate::models::Layout = serde_json::from_value(json!({
        "id": "checkout-draft",
        "name": "Draft checkout",
        "interactive": true,
        "canvas_orientation": "landscape",
        "widgets": [{
            "id": "draft-laptops",
            "widget_type": "dropdown",
            "x": 8.0, "y": 16.0, "w": 30.0, "h": 10.0, "z": 2,
            "props": {
                "label": "Laptop",
                "options_from": "table",
                "options_table_id": table.id,
                "options_value_key": "laptop_number"
            }
        }]
    }))
    .unwrap();
    repo.save_layout(&never_published).await.unwrap();

    let app = crate::api::router(state);
    let cap = auth.issue_player_capability("kiosk-1", 0);
    let admin = session(&repo, "dropdown-admin", "admin").await;
    let viewer = session(&repo, "dropdown-viewer", "viewer").await;

    let (status, _) = http(
        &app,
        "GET",
        "/api/data/options?client_id=kiosk-1&layout_id=checkout-live&widget=laptops",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = http_cap(
        &app,
        "/api/data/options?client_id=kiosk-1&layout_id=checkout-live&widget=laptops",
        &cap,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let values: Vec<&str> = body["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["value"].as_str())
        .collect();
    assert_eq!(values, vec!["2", "3"], "a saved table dropdown must load even when the last publish predates it");

    let (status, body) = http_cap(
        &app,
        "/api/data/options?client_id=kiosk-1&layout_id=checkout-draft&widget=draft-laptops",
        &cap,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["options"].as_array().unwrap().len(), 2);

    let (status, body) = http_cap(
        &app,
        "/api/data/options?client_id=kiosk-1&layout_id=checkout-live&widget=title",
        &cap,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["options"], json!([]), "only the bound dropdown widget may read its table");

    let (status, body) = http_cap(
        &app,
        "/api/data/options?client_id=kiosk-1&layout_id=checkout-live&widget=missing",
        &cap,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["options"], json!([]));

    let (status, _) = http(
        &app,
        "GET",
        "/api/data/options/preview?layout_id=checkout-live&widget=laptops",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = http(
        &app,
        "GET",
        "/api/data/options/preview?layout_id=checkout-live&widget=laptops",
        Some(&viewer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = http(
        &app,
        "GET",
        "/api/data/options/preview?layout_id=checkout-live&widget=laptops",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let preview_values: Vec<&str> = body["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["value"].as_str())
        .collect();
    assert_eq!(preview_values, vec!["2", "3"]);

    let (status, body) = http(
        &app,
        "GET",
        "/api/data/options/preview?layout_id=checkout-live&widget=title",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["options"], json!([]));
}

async fn http_cap(app: &axum::Router, uri: &str, capability: &str) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("x-screentra-player-capability", capability)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
