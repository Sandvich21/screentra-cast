//! Outgoing email for e-sign links: a small SMTP client (STARTTLS, implicit
//! TLS, or plain for a relay on the local network), the SMTP settings, and a
//! log of what was sent (never the link itself).
//!
//! The SMTP password is kept in a file beside the seal key (mode 0600), not in
//! the database, and is never sent back to the browser.

use super::*;
use serde::Serialize;
use std::io::Write as _;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const MAX_REPLY_LINES: usize = 64;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SmtpSettings {
    #[serde(default)]
    pub host: String,
    #[serde(default = "d_port")]
    pub port: u16,
    /// "starttls", "tls" (implicit, port 465) or "none" (local relay only).
    #[serde(default = "d_security")]
    pub security: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub from_email: String,
    #[serde(default)]
    pub from_name: String,
}
fn d_port() -> u16 { 587 }
fn d_security() -> String { "starttls".into() }

impl Default for SmtpSettings {
    fn default() -> Self { SmtpSettings { host: String::new(), port: 587, security: "starttls".into(), username: String::new(), from_email: String::new(), from_name: "Screentra e-sign".into() } }
}

fn no_breaks(s: &str) -> bool { !s.chars().any(|c| c == '\r' || c == '\n' || c == '\0') }

pub fn valid_email(e: &str) -> bool {
    let e = e.trim();
    let Some((local, domain)) = e.rsplit_once('@') else { return false };
    !local.is_empty() && local.len() <= 64 && domain.contains('.') && domain.len() <= 253 && e.len() <= 254
        && !e.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | ',' | ';' | '"' | '(' | ')' | '[' | ']' | '\\'))
}

impl SmtpSettings {
    pub fn clean(mut self) -> Result<SmtpSettings, String> {
        self.host = self.host.trim().to_string();
        self.username = self.username.trim().to_string();
        self.from_email = self.from_email.trim().to_ascii_lowercase();
        self.from_name = self.from_name.trim().chars().take(80).collect();
        if self.host.is_empty() || self.host.len() > 253 || !self.host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == ':') {
            return Err("Enter the mail server's host name".into());
        }
        if self.port == 0 { return Err("Enter the mail server's port".into()); }
        if !["starttls", "tls", "none"].contains(&self.security.as_str()) { return Err("Security must be STARTTLS, TLS or none".into()); }
        if !valid_email(&self.from_email) { return Err("Enter the address emails are sent from".into()); }
        if !no_breaks(&self.username) || self.username.len() > 254 || !no_breaks(&self.from_name) { return Err("Bad user name or sender name".into()); }
        if self.security == "none" && !self.username.is_empty() && !is_local_host(&self.host) {
            return Err("A password is only sent over an encrypted connection; choose STARTTLS or TLS".into());
        }
        Ok(self)
    }
    pub fn configured(&self) -> bool { !self.host.is_empty() && !self.from_email.is_empty() }
}

fn is_local_host(h: &str) -> bool { h == "localhost" || h == "127.0.0.1" || h == "::1" }

// ── Stored settings ─────────────────────────────────────────────────────────

pub async fn get_setting(repo: &ClientRepository, key: &str) -> Result<Option<Value>, OpError> {
    let rows = q(repo, "SELECT value_json FROM esign_settings WHERE key = ?1", &[DVal::t(key)]).await?;
    Ok(rows.first().and_then(|r| serde_json::from_str(&r[0].s()).ok()))
}

pub async fn put_setting(repo: &ClientRepository, key: &str, value: &Value, by: &str) -> Result<(), OpError> {
    x(repo, "INSERT INTO esign_settings (key, value_json, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (key) DO UPDATE SET value_json = ?2, updated_at = ?3, updated_by = ?4",
        &[DVal::t(key), DVal::t(value.to_string()), DVal::t(now()), DVal::t(by)]).await?;
    Ok(())
}

pub async fn smtp_settings(repo: &ClientRepository) -> Result<SmtpSettings, OpError> {
    Ok(get_setting(repo, "smtp").await?.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default())
}

fn password_path() -> std::path::PathBuf { seal::key_path().with_file_name("smtp-password") }

pub fn has_password() -> bool { std::fs::metadata(password_path()).map(|m| m.len() > 0).unwrap_or(false) }

fn read_password() -> Option<String> {
    let s = std::fs::read_to_string(password_path()).ok()?;
    let s = s.trim_end_matches(['\r', '\n']).to_string();
    (!s.is_empty()).then_some(s)
}

/// Store (or with `None`, remove) the SMTP password, readable only by the server.
pub fn set_password(pw: Option<&str>) -> Result<(), String> {
    let path = password_path();
    match pw {
        None => { let _ = std::fs::remove_file(&path); Ok(()) }
        Some(p) => {
            if p.len() > 512 || !no_breaks(p) { return Err("The password is too long or has line breaks".into()); }
            if let Some(dir) = path.parent() { std::fs::create_dir_all(dir).map_err(|e| e.to_string())?; }
            let tmp = path.with_extension("tmp");
            {
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create(true).truncate(true);
                #[cfg(unix)]
                { use std::os::unix::fs::OpenOptionsExt; opts.mode(0o600); }
                let mut f = opts.open(&tmp).map_err(|e| e.to_string())?;
                f.write_all(p.as_bytes()).map_err(|e| e.to_string())?;
            }
            std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
        }
    }
}

// ── Message ─────────────────────────────────────────────────────────────────

pub struct Message { pub to: String, pub subject: String, pub text: String }

fn encode_header(s: &str) -> String {
    if s.is_ascii() { s.to_string() } else { format!("=?UTF-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(s.as_bytes())) }
}

fn render_message(cfg: &SmtpSettings, m: &Message) -> String {
    let from = if cfg.from_name.is_empty() { cfg.from_email.clone() } else { format!("{} <{}>", encode_header(&cfg.from_name.replace('"', "")), cfg.from_email) };
    let domain = cfg.from_email.rsplit_once('@').map(|(_, d)| d).unwrap_or("localhost");
    let body = base64::engine::general_purpose::STANDARD.encode(m.text.replace("\r\n", "\n").replace('\n', "\r\n").as_bytes());
    let mut out = String::new();
    out.push_str(&format!("From: {from}\r\nTo: <{}>\r\nSubject: {}\r\n", m.to, encode_header(&m.subject)));
    out.push_str(&format!("Date: {}\r\nMessage-ID: <{}@{domain}>\r\n", Utc::now().to_rfc2822(), Uuid::new_v4()));
    out.push_str("MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\nAuto-Submitted: auto-generated\r\n\r\n");
    for chunk in body.as_bytes().chunks(76) { out.push_str(std::str::from_utf8(chunk).unwrap_or("")); out.push_str("\r\n"); }
    out
}

// ── SMTP ────────────────────────────────────────────────────────────────────

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

async fn reply(r: &mut BufReader<Box<dyn Io>>) -> Result<(u16, String), String> {
    let mut text = String::new();
    for _ in 0..MAX_REPLY_LINES {
        let mut line = String::new();
        let n = tokio::time::timeout(IO_TIMEOUT, r.read_line(&mut line)).await.map_err(|_| "The mail server stopped answering".to_string())?.map_err(|e| e.to_string())?;
        if n == 0 || line.len() < 3 { return Err("The mail server closed the connection".into()); }
        let code: u16 = line[..3].parse().map_err(|_| "The mail server sent a bad reply".to_string())?;
        text.push_str(line.get(4..).unwrap_or("").trim_end());
        text.push(' ');
        if line.as_bytes().get(3) != Some(&b'-') { return Ok((code, text.trim().to_string())); }
    }
    Err("The mail server's reply is too long".into())
}

async fn cmd(r: &mut BufReader<Box<dyn Io>>, line: &str, want: &[u16], what: &str) -> Result<String, String> {
    tokio::time::timeout(IO_TIMEOUT, async { r.get_mut().write_all(line.as_bytes()).await?; r.get_mut().write_all(b"\r\n").await?; r.get_mut().flush().await })
        .await.map_err(|_| "The mail server stopped answering".to_string())?.map_err(|e| e.to_string())?;
    let (code, text) = reply(r).await?;
    if !want.contains(&code) { return Err(format!("{what}: the mail server said {code} {}", text.chars().take(200).collect::<String>())); }
    Ok(text)
}

fn tls_connector() -> tokio_rustls::TlsConnector {
    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = tokio_rustls::rustls::ClientConfig::builder_with_provider(Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions().expect("tls versions")
        .with_root_certificates(roots).with_no_client_auth();
    tokio_rustls::TlsConnector::from(Arc::new(cfg))
}

async fn wrap_tls(stream: Box<dyn Io>, host: &str) -> Result<Box<dyn Io>, String> {
    let name = tokio_rustls::rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|_| "Bad mail server name".to_string())?;
    let tls = tokio::time::timeout(IO_TIMEOUT, tls_connector().connect(name, stream)).await
        .map_err(|_| "TLS handshake with the mail server timed out".to_string())?
        .map_err(|e| format!("TLS with the mail server failed: {e}"))?;
    Ok(Box::new(tls))
}

/// Send one message. Errors are short and safe to show to an administrator.
pub async fn send(cfg: &SmtpSettings, password: Option<&str>, m: &Message) -> Result<(), String> {
    if !cfg.configured() { return Err("Email is not set up. Add the mail server under E-Signatures > Settings.".into()); }
    if !valid_email(&m.to) || !no_breaks(&m.subject) { return Err("Bad recipient or subject".into()); }
    let tcp = tokio::time::timeout(IO_TIMEOUT, TcpStream::connect((cfg.host.as_str(), cfg.port))).await
        .map_err(|_| format!("Could not reach {}:{} (timed out)", cfg.host, cfg.port))?
        .map_err(|e| format!("Could not reach {}:{}: {e}", cfg.host, cfg.port))?;
    let mut stream: Box<dyn Io> = Box::new(tcp);
    if cfg.security == "tls" { stream = wrap_tls(stream, &cfg.host).await?; }
    let mut r = BufReader::new(stream);
    let (code, text) = reply(&mut r).await?;
    if code != 220 { return Err(format!("The mail server said {code} {text}")); }
    let ehlo = cmd(&mut r, "EHLO screentra-cast", &[250], "Greeting").await?;
    let mut caps = ehlo.to_ascii_uppercase();
    if cfg.security == "starttls" {
        if !caps.contains("STARTTLS") { return Err("The mail server does not offer STARTTLS; choose TLS or another server".into()); }
        cmd(&mut r, "STARTTLS", &[220], "STARTTLS").await?;
        let inner = r.into_inner();
        r = BufReader::new(wrap_tls(inner, &cfg.host).await?);
        caps = cmd(&mut r, "EHLO screentra-cast", &[250], "Greeting").await?.to_ascii_uppercase();
    }
    if !cfg.username.is_empty() {
        let pw = password.ok_or("The SMTP password is not set")?;
        if cfg.security == "none" && !is_local_host(&cfg.host) { return Err("Refusing to send a password without encryption".into()); }
        if caps.contains("PLAIN") {
            let token = base64::engine::general_purpose::STANDARD.encode(format!("\0{}\0{}", cfg.username, pw));
            cmd(&mut r, &format!("AUTH PLAIN {token}"), &[235], "Sign-in").await?;
        } else {
            cmd(&mut r, "AUTH LOGIN", &[334], "Sign-in").await?;
            cmd(&mut r, &base64::engine::general_purpose::STANDARD.encode(&cfg.username), &[334], "Sign-in").await?;
            cmd(&mut r, &base64::engine::general_purpose::STANDARD.encode(pw), &[235], "Sign-in").await?;
        }
    }
    cmd(&mut r, &format!("MAIL FROM:<{}>", cfg.from_email), &[250], "Sender").await?;
    cmd(&mut r, &format!("RCPT TO:<{}>", m.to.trim()), &[250, 251], "Recipient").await?;
    cmd(&mut r, "DATA", &[354], "Message").await?;
    // Base64 body lines never start with '.', so no dot-stuffing is needed.
    let data = render_message(cfg, m);
    cmd(&mut r, &format!("{data}."), &[250], "Message").await?;
    let _ = cmd(&mut r, "QUIT", &[221], "Quit").await;
    Ok(())
}

/// Send with the stored settings and record the attempt (without the body).
pub async fn send_logged(repo: &ClientRepository, purpose: &str, document_id: Option<&str>, m: &Message) -> Result<(), String> {
    let cfg = smtp_settings(repo).await.map_err(|e| format!("{e:?}"))?;
    let pw = read_password();
    let r = send(&cfg, pw.as_deref(), m).await;
    let _ = x(repo, "INSERT INTO esign_mail_log (id, at, to_email, subject, purpose, document_id, status, error) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)", &[
        DVal::t(Uuid::new_v4().to_string()), DVal::t(now()), DVal::t(&m.to), DVal::t(&m.subject), DVal::t(purpose), DVal::ot(document_id),
        DVal::t(if r.is_ok() { "sent" } else { "failed" }), DVal::ot(r.as_ref().err().map(String::as_str)),
    ]).await;
    r
}

// ── Admin handlers ──────────────────────────────────────────────────────────

pub(super) async fn get_smtp_handler(State(repo): State<ClientRepository>) -> Result<Json<Value>, OpError> {
    let cfg = smtp_settings(&repo).await?;
    let log = q(&repo, "SELECT at, to_email, subject, purpose, status, error FROM esign_mail_log ORDER BY at DESC LIMIT 20", &[]).await?;
    let log: Vec<Value> = log.iter().map(|r| json!({"at": r[0].s(), "to": r[1].s(), "subject": r[2].s(), "purpose": r[3].s(), "status": r[4].s(), "error": r[5].text()})).collect();
    Ok(Json(json!({"smtp": cfg, "configured": cfg.configured(), "has_password": has_password(), "log": log})))
}

#[derive(Deserialize)]
pub(super) struct SmtpPayload {
    #[serde(flatten)]
    smtp: SmtpSettings,
    /// New password; missing keeps the stored one, "" removes it.
    #[serde(default)]
    password: Option<String>,
}

pub(super) async fn put_smtp_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Json(p): Json<SmtpPayload>) -> Result<Json<Value>, OpError> {
    let cfg = p.smtp.clean().map_err(OpError::Invalid)?;
    if let Some(pw) = &p.password {
        set_password(if pw.is_empty() { None } else { Some(pw) }).map_err(OpError::Invalid)?;
    }
    put_setting(&repo, "smtp", &serde_json::to_value(&cfg).unwrap_or(Value::Null), &principal.username).await?;
    audit(&repo, &admin_origin(&principal), "smtp_settings_saved", None, None, None, None, json!({"host": cfg.host, "port": cfg.port, "security": cfg.security, "password_changed": p.password.is_some()})).await;
    Ok(Json(json!({"smtp": cfg, "configured": cfg.configured(), "has_password": has_password()})))
}

#[derive(Deserialize)]
pub(super) struct TestMail { to: String }

pub(super) async fn test_smtp_handler(State(repo): State<ClientRepository>, Extension(principal): Principal, Json(p): Json<TestMail>) -> Response {
    let to = p.to.trim().to_ascii_lowercase();
    if !valid_email(&to) { return deny(StatusCode::BAD_REQUEST, "Enter an email address to send the test to"); }
    let m = Message { to, subject: "Screentra e-sign: test email".into(), text: format!("This is a test from the Screentra e-sign add-on, sent by {}.\n\nIf you can read this, signing links will reach people.\n", principal.username) };
    match send_logged(&repo, "test", None, &m).await {
        Ok(()) => Json(json!({"sent": true})).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": e}))).into_response(),
    }
}

#[cfg(test)]
pub mod sink {
    //! A tiny SMTP server for tests: accepts everything, keeps the messages.
    use super::*;
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    pub struct Sink { pub messages: StdMutex<Vec<(String, String, String)>> }

    impl Sink {
        /// (recipient, decoded body) of every message so far.
        pub fn bodies(&self) -> Vec<(String, String)> {
            self.messages.lock().unwrap().iter().map(|(_, to, data)| {
                let body = data.split("\r\n\r\n").nth(1).unwrap_or("").replace("\r\n", "");
                (to.clone(), String::from_utf8(base64::engine::general_purpose::STANDARD.decode(body.trim()).unwrap_or_default()).unwrap_or_default())
            }).collect()
        }
    }

    pub async fn start() -> (Arc<Sink>, u16) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let sink = Arc::new(Sink::default());
        let s2 = sink.clone();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else { return };
                let sink = s2.clone();
                tokio::spawn(async move {
                    let (rd, mut wr) = sock.into_split();
                    let mut rd = BufReader::new(rd);
                    let _ = wr.write_all(b"220 sink ESMTP\r\n").await;
                    let (mut from, mut to, mut data, mut in_data) = (String::new(), String::new(), String::new(), false);
                    loop {
                        let mut line = String::new();
                        if rd.read_line(&mut line).await.unwrap_or(0) == 0 { return; }
                        if in_data {
                            if line == ".\r\n" {
                                in_data = false;
                                sink.messages.lock().unwrap().push((from.clone(), to.clone(), data.clone()));
                                let _ = wr.write_all(b"250 queued\r\n").await;
                            } else { data.push_str(&line); }
                            continue;
                        }
                        let up = line.to_ascii_uppercase();
                        let resp: &[u8] = if up.starts_with("EHLO") { b"250-sink\r\n250 AUTH PLAIN\r\n" }
                            else if up.starts_with("AUTH") { b"235 ok\r\n" }
                            else if up.starts_with("MAIL FROM:") { from = line[10..].trim().to_string(); b"250 ok\r\n" }
                            else if up.starts_with("RCPT TO:") { to = line[8..].trim().trim_matches(['<', '>']).to_string(); b"250 ok\r\n" }
                            else if up.starts_with("DATA") { in_data = true; data.clear(); b"354 go\r\n" }
                            else if up.starts_with("QUIT") { let _ = wr.write_all(b"221 bye\r\n").await; return; }
                            else { b"250 ok\r\n" };
                        let _ = wr.write_all(resp).await;
                    }
                });
            }
        });
        (sink, port)
    }
}
