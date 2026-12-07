//! The signed HTTP client for the e-sign bridge API (`docs/esign/bridge.md`, the
//! e-sign server's `docs/bridge-api.md`).
//!
//! * Every request is signed with this server's Ed25519 key (canonical string
//!   `ESIGN-BRIDGE-V1`), with a fresh random nonce and the current time.
//! * Every response to a signed request must carry a valid
//!   `X-Esign-Server-Signature` made with the e-sign key pinned at pairing over
//!   *our* nonce, the status and the body hash. Anything else is treated as if
//!   e-sign could not be reached: a proxy error page, a forged or replayed answer
//!   and a server that lost its key all look the same, and none of them is
//!   believed.
//! * TLS: with a custom CA (e.g. the Caddy internal root of a LAN e-sign server)
//!   only that CA is trusted, with the normal host name / IP check; without one the
//!   public WebPKI roots are used.

use base64::{engine::general_purpose::STANDARD, Engine};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const REQUEST_PREFIX: &str = "ESIGN-BRIDGE-V1";
pub const RESPONSE_PREFIX: &str = "ESIGN-BRIDGE-V1-RESPONSE";
/// Largest e-sign answer we read (a draft with many rows, a document with revisions).
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PEM_BYTES: usize = 64 * 1024;

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The canonical request string, byte for byte as the e-sign server rebuilds it.
pub fn canonical_request(peer: &str, method: &str, path_and_query: &str, ts: &str, nonce: &str, body: &[u8]) -> String {
    [REQUEST_PREFIX, peer, &method.to_ascii_uppercase(), path_and_query, ts, nonce, &sha256_hex(body)].join("\n")
}

pub fn canonical_response(nonce: &str, status: u16, body: &[u8]) -> String {
    [RESPONSE_PREFIX, nonce, &status.to_string(), &sha256_hex(body)].join("\n")
}

/// 32 random hex characters (inside the server's 16-64 `[A-Za-z0-9_-]` rule).
pub fn new_nonce() -> String { uuid::Uuid::new_v4().simple().to_string() }

/// The e-sign server's key fingerprint format: `SHA256:` + 32 hex characters.
pub fn key_fingerprint(public: &[u8]) -> String { format!("SHA256:{}", &sha256_hex(public)[..32]) }

/// Colon-separated upper-case SHA-256 of a DER certificate (what `openssl x509 -fingerprint -sha256` prints).
pub fn cert_fingerprint(der: &[u8]) -> String {
    Sha256::digest(der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

pub fn verify_signature(public: &[u8], msg: &[u8], sig_b64: &str) -> bool {
    let Ok(sig) = STANDARD.decode(sig_b64.trim()) else { return false };
    UnparsedPublicKey::new(&ED25519, public).verify(msg, &sig).is_ok()
}

/// This server's bridge key pair (PKCS#8 DER on disk, never sent anywhere).
pub struct PeerKey { pair: Ed25519KeyPair, der: Vec<u8> }

impl PeerKey {
    pub fn generate() -> Result<PeerKey, String> {
        let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "Could not make a bridge key".to_string())?;
        PeerKey::from_der(der.as_ref())
    }
    pub fn from_der(der: &[u8]) -> Result<PeerKey, String> {
        let pair = Ed25519KeyPair::from_pkcs8(der).map_err(|_| "The stored bridge key is damaged".to_string())?;
        Ok(PeerKey { pair, der: der.to_vec() })
    }
    pub fn der(&self) -> &[u8] { &self.der }
    pub fn public(&self) -> &[u8] { self.pair.public_key().as_ref() }
    pub fn public_b64(&self) -> String { STANDARD.encode(self.public()) }
    pub fn sign_b64(&self, msg: &[u8]) -> String { STANDARD.encode(self.pair.sign(msg).as_ref()) }
}

// ── TLS ──────────────────────────────────────────────────────────────────────

/// Parse a PEM bundle; at least one certificate, nothing else required.
pub fn parse_ca_pem(pem: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    use rustls::pki_types::pem::PemObject;
    if pem.len() > MAX_PEM_BYTES { return Err("The CA file is too large".into()); }
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<_, _>>()
        .map_err(|_| "The CA file is not a PEM certificate".to_string())?;
    if certs.is_empty() { return Err("The CA file has no certificate in it (expected -----BEGIN CERTIFICATE-----)".into()); }
    Ok(certs)
}

/// Remembers the chain the server presented (for showing fingerprints) and
/// delegates the real decision to `inner` (or accepts, for `inspect`).
#[derive(Debug)]
struct Recording {
    inner: Option<Arc<rustls::client::WebPkiServerVerifier>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
    seen: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl ServerCertVerifier for Recording {
    fn verify_server_cert(&self, end_entity: &CertificateDer<'_>, intermediates: &[CertificateDer<'_>], server_name: &ServerName<'_>, ocsp: &[u8], now: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        if let Ok(mut seen) = self.seen.lock() {
            *seen = std::iter::once(end_entity).chain(intermediates.iter()).map(|c| c.as_ref().to_vec()).collect();
        }
        match &self.inner {
            Some(inner) => inner.verify_server_cert(end_entity, intermediates, server_name, ocsp, now),
            None => Ok(ServerCertVerified::assertion()),
        }
    }
    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> { self.provider.signature_verification_algorithms.supported_schemes() }
}

fn tls_config(ca_pem: Option<&str>, verify: bool, seen: Arc<Mutex<Vec<Vec<u8>>>>) -> Result<rustls::ClientConfig, String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    match ca_pem {
        Some(pem) => {
            for cert in parse_ca_pem(pem)? { roots.add(cert).map_err(|e| format!("The CA certificate cannot be used: {e}"))?; }
        }
        None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    }
    let inner = if verify {
        Some(rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone()).build().map_err(|e| format!("TLS setup: {e}"))?)
    } else {
        None
    };
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS setup: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Recording { inner, provider, seen }))
        .with_no_client_auth();
    Ok(config)
}

/// Check and normalize the e-sign base URL (`https://host[:port][/prefix]`, no query).
pub fn normalize_url(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let url = url::Url::parse(raw).map_err(|_| "Enter the e-sign address, e.g. https://esign.example.com".to_string())?;
    if url.scheme() != "https" && url.scheme() != "http" { return Err("The e-sign address must start with https:// (or http:// on a trusted LAN)".into()); }
    if url.host_str().unwrap_or("").is_empty() { return Err("The e-sign address has no host".into()); }
    if !url.username().is_empty() || url.password().is_some() { return Err("Do not put a user name or password in the e-sign address".into()); }
    if url.query().is_some() || url.fragment().is_some() { return Err("The e-sign address must not have ?query or #fragment".into()); }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

/// An HTTP client for one e-sign server.
pub struct Http { client: reqwest::Client, base: String, seen: Arc<Mutex<Vec<Vec<u8>>>> }

impl Http {
    pub fn new(base: &str, ca_pem: Option<&str>, timeout: Duration) -> Result<Http, String> {
        Http::build(base, ca_pem, timeout, true)
    }
    /// TLS without any certificate check: only ever used to *show* an unknown
    /// server's chain to the admin. Nothing is sent but `GET /api/v1`.
    pub fn inspect(base: &str, timeout: Duration) -> Result<Http, String> { Http::build(base, None, timeout, false) }

    fn build(base: &str, ca_pem: Option<&str>, timeout: Duration, verify: bool) -> Result<Http, String> {
        let base = normalize_url(base)?;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls_config(ca_pem, verify, seen.clone())?)
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(5).min(timeout))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("screentra-cast-esign-bridge/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("HTTP client: {e}"))?;
        Ok(Http { client, base, seen })
    }

    /// SHA-256 fingerprints of the certificates the server presented on the last connection (leaf first).
    pub fn presented_chain(&self) -> Vec<String> {
        self.seen.lock().map(|s| s.iter().map(|d| cert_fingerprint(d)).collect()).unwrap_or_default()
    }

    /// The prefix of the base URL ("" or "/esign") that goes in front of `/api/v1/...` in the signed path.
    fn prefix(&self) -> String { url::Url::parse(&self.base).map(|u| u.path().trim_end_matches('/').to_string()).unwrap_or_default() }

    /// Unsigned JSON call (discovery and pairing only).
    pub async fn plain(&self, method: reqwest::Method, path: &str, body: Option<&Value>) -> Result<(u16, Value), CallError> {
        let mut req = self.client.request(method, format!("{}{}", self.base, path));
        if let Some(b) = body { req = req.header("content-type", "application/json").body(b.to_string()); }
        let resp = req.send().await.map_err(CallError::transport)?;
        let status = resp.status().as_u16();
        let bytes = read_limited(resp).await?;
        Ok((status, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
    }

    /// One signed call. `body` is the exact bytes sent (JSON or a PDF).
    pub async fn signed(&self, auth: &Signer<'_>, method: reqwest::Method, path: &str, body: Option<(&[u8], &str)>) -> Result<(u16, Value), CallError> {
        let full_path = format!("{}{}", self.prefix(), path);
        let (raw, content_type) = body.unwrap_or((b"", ""));
        let ts = chrono::Utc::now().timestamp().to_string();
        let nonce = new_nonce();
        let sig = auth.key.sign_b64(canonical_request(auth.peer_id, method.as_str(), &full_path, &ts, &nonce, raw).as_bytes());
        let mut req = self
            .client
            .request(method, format!("{}{}", self.base, path))
            .header("x-esign-peer", auth.peer_id)
            .header("x-esign-timestamp", &ts)
            .header("x-esign-nonce", &nonce)
            .header("x-esign-signature", sig);
        if body.is_some() { req = req.header("content-type", content_type).body(raw.to_vec()); }
        let resp = req.send().await.map_err(CallError::transport)?;
        let status = resp.status().as_u16();
        let server_sig = resp.headers().get("x-esign-server-signature").and_then(|v| v.to_str().ok()).map(str::to_string);
        let bytes = read_limited(resp).await?;
        let verified = server_sig.as_deref().is_some_and(|s| verify_signature(auth.server_public, canonical_response(&nonce, status, &bytes).as_bytes(), s));
        if !verified {
            return Err(CallError::Unverified { status, signed: server_sig.is_some() });
        }
        Ok((status, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
    }
}

async fn read_limited(resp: reqwest::Response) -> Result<Vec<u8>, CallError> {
    use futures_util::StreamExt;
    if resp.content_length().is_some_and(|n| n as usize > MAX_RESPONSE_BYTES) { return Err(CallError::TooLarge); }
    let mut out = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(CallError::transport)?;
        if out.len() + chunk.len() > MAX_RESPONSE_BYTES { return Err(CallError::TooLarge); }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Who signs: the peer id from pairing, our key and the pinned e-sign key.
pub struct Signer<'a> { pub peer_id: &'a str, pub key: &'a PeerKey, pub server_public: &'a [u8] }

#[derive(Debug)]
pub enum CallError {
    /// Could not connect, TLS failed, timed out.
    Transport { message: String, tls: bool },
    /// A response without a valid e-sign signature (proxy error page, forgery, replay, wrong key).
    Unverified { status: u16, signed: bool },
    TooLarge,
}

impl CallError {
    fn transport(e: reqwest::Error) -> CallError {
        let mut text = e.to_string();
        let mut src: Option<&dyn std::error::Error> = std::error::Error::source(&e);
        while let Some(s) = src { text.push_str(": "); text.push_str(&s.to_string()); src = s.source(); }
        let lower = text.to_ascii_lowercase();
        let tls = lower.contains("certificate") || lower.contains("tls") || lower.contains("handshake") || lower.contains("unknownissuer");
        let message = if e.is_timeout() { "The e-sign server did not answer in time".to_string() }
            else if tls { format!("TLS check failed ({})", short(&text)) }
            else if e.is_connect() { "The e-sign server cannot be reached (connection refused or no route)".to_string() }
            else { format!("Request to the e-sign server failed ({})", short(&text)) };
        CallError::Transport { message, tls }
    }
    pub fn message(&self) -> String {
        match self {
            CallError::Transport { message, .. } => message.clone(),
            CallError::Unverified { status, signed: false } if *status >= 500 => format!("The e-sign server is unavailable (HTTP {status} from a proxy, not signed by e-sign)"),
            CallError::Unverified { status: 401, signed: false } => "The e-sign server refused the bridge signature (revoked pairing, clock off by more than 5 minutes, or a reused nonce)".into(),
            CallError::Unverified { status, signed: false } => format!("Unsigned answer from the e-sign address (HTTP {status}); it is not trusted"),
            CallError::Unverified { status, signed: true } => format!("The answer's e-sign signature does not verify (HTTP {status}); it was ignored. If e-sign was reinstalled with a new key, pair again"),
            CallError::TooLarge => "The e-sign answer was too large".into(),
        }
    }
    pub fn is_auth_refusal(&self) -> bool { matches!(self, CallError::Unverified { status: 401, signed: false }) }
}

fn short(s: &str) -> String { s.chars().take(240).collect() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_strings_match_the_spec() {
        let body = br#"{"a":1}"#;
        let c = canonical_request("peer-1", "post", "/api/v1/entries?x=1", "1765000000", "abcdefabcdefabcdef", body);
        assert_eq!(c, format!("ESIGN-BRIDGE-V1\npeer-1\nPOST\n/api/v1/entries?x=1\n1765000000\nabcdefabcdefabcdef\n{}", sha256_hex(body)));
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(canonical_response("n", 201, b""), "ESIGN-BRIDGE-V1-RESPONSE\nn\n201\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        let n = new_nonce();
        assert!(n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(n, new_nonce());
    }

    #[test]
    fn keys_sign_and_verify_and_tampering_fails() {
        let k = PeerKey::generate().unwrap();
        let again = PeerKey::from_der(k.der()).unwrap();
        assert_eq!(k.public(), again.public());
        let sig = k.sign_b64(b"hello");
        assert!(verify_signature(k.public(), b"hello", &sig));
        assert!(!verify_signature(k.public(), b"hellO", &sig));
        assert!(!verify_signature(PeerKey::generate().unwrap().public(), b"hello", &sig));
        assert!(!verify_signature(k.public(), b"hello", "not base64!"));
        assert!(key_fingerprint(k.public()).starts_with("SHA256:") && key_fingerprint(k.public()).len() == 39);
        assert!(PeerKey::from_der(b"junk").is_err());
    }

    #[test]
    fn urls_are_checked() {
        assert_eq!(normalize_url(" https://11.1.1.18/ ").unwrap(), "https://11.1.1.18");
        assert_eq!(normalize_url("https://e.example.com/esign/").unwrap(), "https://e.example.com/esign");
        for bad in ["ftp://x", "https://u:p@x", "https://x/?a=1", "x", "https://x/#f", ""] { assert!(normalize_url(bad).is_err(), "{bad}"); }
    }

    #[test]
    fn ca_pem_must_contain_a_certificate() {
        assert!(parse_ca_pem("hello").is_err());
        assert!(parse_ca_pem("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n").is_err());
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let pem = cert.cert.pem();
        let der = parse_ca_pem(&pem).unwrap();
        assert_eq!(der.len(), 1);
        assert_eq!(cert_fingerprint(der[0].as_ref()).len(), 95);
    }
}
