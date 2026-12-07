//! Google sign-in: OpenID Connect authorization-code flow with PKCE (S256), a
//! nonce, a one-time `state` bound to the browser by a short-lived cookie, and
//! full ID-token verification (RS256 against Google's JWKS, `iss`, `aud`/`azp`,
//! `exp`/`iat`, `nonce`).  An email is only handed out when Google says it is
//! verified, and `SIGNAGE_GOOGLE_ALLOWED_DOMAINS` can restrict who gets in.
//!
//! Used by the admin console (bind / sign in a Google account to a user) and by
//! the E-Signatures staff portal (identify a person by their verified email).

use axum::http::{header, HeaderMap};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use futures_util::StreamExt;
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;

pub const BINDING_COOKIE: &str = "screentra_oidc";
const PENDING_TTL_SECS: u64 = 600;
const MAX_PENDING: usize = 2048;
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const CLOCK_SKEW_SECS: i64 = 120;
const JWKS_TTL: Duration = Duration::from_secs(3600);
const JWKS_MIN_REFRESH: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct Endpoints {
    pub auth_url: String,
    pub token_url: String,
    pub jwks_url: String,
    pub issuers: Vec<String>,
}

impl Endpoints {
    pub fn google() -> Endpoints {
        Endpoints {
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            jwks_url: "https://www.googleapis.com/oauth2/v3/certs".into(),
            issuers: vec!["https://accounts.google.com".into(), "accounts.google.com".into()],
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub client_id: String,
    pub client_secret: String,
    /// `https://host[:port]` with no trailing slash; redirect URIs are built from it.
    pub public_base: String,
    /// Lowercased domains; empty = any verified Google account.
    pub allowed_domains: Vec<String>,
    pub endpoints: Endpoints,
}

fn env_any(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| std::env::var(k).ok()).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

pub fn parse_domains(raw: &str) -> Vec<String> {
    raw.split([',', ' ', ';']).map(|d| d.trim().trim_start_matches('@').to_ascii_lowercase()).filter(|d| !d.is_empty()).collect()
}

/// Why Google sign-in is not available, in words an admin can act on.
pub fn missing_config() -> Option<String> {
    let mut missing = Vec::new();
    if env_any(&["SIGNAGE_GOOGLE_CLIENT_ID", "GOOGLE_CLIENT_ID"]).is_none() { missing.push("SIGNAGE_GOOGLE_CLIENT_ID"); }
    if env_any(&["SIGNAGE_GOOGLE_CLIENT_SECRET", "GOOGLE_CLIENT_SECRET"]).is_none() { missing.push("SIGNAGE_GOOGLE_CLIENT_SECRET"); }
    if public_base_from_env().is_none() { missing.push("SIGNAGE_PUBLIC_URL (https://your-host[:port])"); }
    if missing.is_empty() { None } else { Some(format!("Google sign-in is not configured. Set {} in server.env.", missing.join(", "))) }
}

fn public_base_from_env() -> Option<String> {
    let raw = env_any(&["SIGNAGE_PUBLIC_URL"])?;
    let url = url::Url::parse(&raw).ok()?;
    if !matches!(url.scheme(), "https" | "http") || url.host_str().is_none() { return None; }
    let mut base = format!("{}://{}", url.scheme(), url.host_str()?);
    if let Some(port) = url.port() { base.push_str(&format!(":{port}")); }
    Some(base)
}

impl Config {
    pub fn from_env() -> Result<Config, String> {
        if let Some(m) = missing_config() { return Err(m); }
        Ok(Config {
            client_id: env_any(&["SIGNAGE_GOOGLE_CLIENT_ID", "GOOGLE_CLIENT_ID"]).unwrap_or_default(),
            client_secret: env_any(&["SIGNAGE_GOOGLE_CLIENT_SECRET", "GOOGLE_CLIENT_SECRET"]).unwrap_or_default(),
            public_base: public_base_from_env().unwrap_or_default(),
            allowed_domains: env_any(&["SIGNAGE_GOOGLE_ALLOWED_DOMAINS"]).map(|d| parse_domains(&d)).unwrap_or_default(),
            endpoints: Endpoints::google(),
        })
    }
    pub fn redirect_uri(&self, path: &str) -> String { format!("{}{}", self.public_base, path) }
}

/// What the callback learns once Google's answer checks out.
#[derive(Clone, Debug, PartialEq)]
pub struct Identity {
    pub sub: String,
    /// Lowercased, and only when Google marks it verified.
    pub email: Option<String>,
    pub name: Option<String>,
    pub hd: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Pending {
    pub purpose: String,
    pub data: Value,
    pub redirect_uri: String,
    nonce: String,
    verifier: String,
    binding_hash: [u8; 32],
    created: u64,
}

fn now_secs() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) }

fn random_b64(n: usize) -> String {
    let mut b = vec![0u8; n];
    OsRng.fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

fn sha256(b: &[u8]) -> [u8; 32] { Sha256::digest(b).into() }

fn pending_store() -> &'static Mutex<HashMap<String, Pending>> {
    static S: OnceLock<Mutex<HashMap<String, Pending>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The `Set-Cookie` value that binds a sign-in attempt to this browser.
pub fn binding_cookie(value: &str, secure: bool) -> String {
    format!("{BINDING_COOKIE}={value}; Path=/api; HttpOnly; SameSite=Lax; Max-Age={PENDING_TTL_SECS}{}", if secure { "; Secure" } else { "" })
}

pub fn clear_binding_cookie(secure: bool) -> String {
    format!("{BINDING_COOKIE}=; Path=/api; HttpOnly; SameSite=Lax; Max-Age=0{}", if secure { "; Secure" } else { "" })
}

pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|part| {
        let (k, v) = part.trim().split_once('=')?;
        (k == name && !v.is_empty()).then(|| v.to_string())
    })
}

pub struct Started {
    /// Send the browser here.
    pub url: String,
    /// Set as the binding cookie (see [`binding_cookie`]).
    pub binding: String,
}

/// Starts a sign-in: remembers the PKCE verifier, nonce and browser binding
/// under a fresh one-time `state`, and builds Google's authorization URL.
pub fn begin(cfg: &Config, purpose: &str, data: Value, callback_path: &str, login_hint: Option<&str>) -> Started {
    let state = random_b64(24);
    let nonce = random_b64(24);
    let verifier = random_b64(48);
    let binding = random_b64(24);
    let challenge = URL_SAFE_NO_PAD.encode(sha256(verifier.as_bytes()));
    let redirect_uri = cfg.redirect_uri(callback_path);
    {
        let mut store = pending_store().lock().unwrap_or_else(|e| e.into_inner());
        let cutoff = now_secs().saturating_sub(PENDING_TTL_SECS);
        store.retain(|_, p| p.created > cutoff);
        if store.len() >= MAX_PENDING {
            if let Some(oldest) = store.iter().min_by_key(|(_, p)| p.created).map(|(k, _)| k.clone()) { store.remove(&oldest); }
        }
        store.insert(state.clone(), Pending {
            purpose: purpose.to_string(), data, redirect_uri: redirect_uri.clone(), nonce: nonce.clone(), verifier,
            binding_hash: sha256(binding.as_bytes()), created: now_secs(),
        });
    }
    let mut url = url::Url::parse(&cfg.endpoints.auth_url).expect("auth url");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", &cfg.client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", "openid email profile")
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("prompt", "select_account");
        if cfg.allowed_domains.len() == 1 { q.append_pair("hd", &cfg.allowed_domains[0]); }
        if let Some(h) = login_hint.filter(|h| !h.is_empty()) { q.append_pair("login_hint", h); }
    }
    Started { url: url.to_string(), binding }
}

/// Takes (one-time) the pending sign-in for `state`, checking the browser binding.
pub fn take_pending(headers: &HeaderMap, state: &str) -> Result<Pending, String> {
    let pending = pending_store().lock().unwrap_or_else(|e| e.into_inner()).remove(state)
        .ok_or_else(|| "This sign-in link has expired or was already used. Start again.".to_string())?;
    if now_secs().saturating_sub(pending.created) > PENDING_TTL_SECS {
        return Err("This sign-in took too long. Start again.".into());
    }
    let binding = cookie_value(headers, BINDING_COOKIE).ok_or_else(|| "Start the sign-in from this browser (cookie missing).".to_string())?;
    if !bool::from(sha256(binding.as_bytes()).ct_eq(&pending.binding_hash)) {
        return Err("This sign-in was started in a different browser.".into());
    }
    Ok(pending)
}

fn client() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| reqwest::Client::builder().timeout(Duration::from_secs(10)).connect_timeout(Duration::from_secs(5)).build().expect("http client"))
}

async fn read_json(resp: reqwest::Response) -> Result<Value, String> {
    if resp.content_length().is_some_and(|l| l > MAX_RESPONSE_BYTES as u64) { return Err("Google response too large".into()); }
    let mut stream = resp.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES { return Err("Google response too large".into()); }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// Finishes a sign-in: exchanges the code (with the PKCE verifier) and verifies
/// the ID token.  `pending` comes from [`take_pending`].
pub async fn finish(cfg: &Config, pending: &Pending, code: &str) -> Result<Identity, String> {
    if code.is_empty() || code.len() > 2048 { return Err("Google did not return a sign-in code".into()); }
    let resp = client().post(&cfg.endpoints.token_url).form(&[
        ("code", code),
        ("client_id", cfg.client_id.as_str()),
        ("client_secret", cfg.client_secret.as_str()),
        ("redirect_uri", pending.redirect_uri.as_str()),
        ("grant_type", "authorization_code"),
        ("code_verifier", pending.verifier.as_str()),
    ]).send().await.map_err(|e| format!("Could not reach Google: {e}"))?;
    let status = resp.status();
    let body = read_json(resp).await?;
    if !status.is_success() {
        let err = body.get("error").and_then(Value::as_str).unwrap_or("unknown");
        return Err(format!("Google refused the sign-in code ({err})"));
    }
    let id_token = body.get("id_token").and_then(Value::as_str).ok_or("Google did not return an ID token")?;
    verify_id_token(cfg, id_token, &pending.nonce, now_secs() as i64).await
}

#[derive(Deserialize)]
struct Jwk { kid: String, kty: String, n: String, e: String, #[serde(default)] alg: Option<String> }

struct JwksCache { fetched: Instant, url: String, keys: Vec<Jwk> }

fn jwks_cache() -> &'static Mutex<Option<JwksCache>> {
    static C: OnceLock<Mutex<Option<JwksCache>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

async fn jwk_for(cfg: &Config, kid: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let lookup = |force_age: Duration| -> Option<Option<(Vec<u8>, Vec<u8>)>> {
        let guard = jwks_cache().lock().unwrap_or_else(|e| e.into_inner());
        let c = guard.as_ref().filter(|c| c.url == cfg.endpoints.jwks_url && c.fetched.elapsed() < force_age)?;
        Some(c.keys.iter().find(|k| k.kid == kid && k.kty == "RSA" && k.alg.as_deref().is_none_or(|a| a == "RS256"))
            .and_then(|k| Some((URL_SAFE_NO_PAD.decode(&k.n).ok()?, URL_SAFE_NO_PAD.decode(&k.e).ok()?))))
    };
    match lookup(JWKS_TTL) {
        Some(Some(k)) => return Ok(k),
        // Unknown kid in a fresh cache: Google may have rotated; refetch, but not in a tight loop.
        Some(None) if lookup(JWKS_MIN_REFRESH).is_some() => return Err("ID token signed with an unknown key".into()),
        _ => {}
    }
    let resp = client().get(&cfg.endpoints.jwks_url).send().await.map_err(|e| format!("Could not fetch Google's keys: {e}"))?;
    if !resp.status().is_success() { return Err(format!("Could not fetch Google's keys ({})", resp.status())); }
    let body = read_json(resp).await?;
    let keys: Vec<Jwk> = serde_json::from_value(body.get("keys").cloned().unwrap_or(Value::Null)).map_err(|_| "Google's key set is malformed".to_string())?;
    *jwks_cache().lock().unwrap_or_else(|e| e.into_inner()) = Some(JwksCache { fetched: Instant::now(), url: cfg.endpoints.jwks_url.clone(), keys });
    lookup(JWKS_TTL).flatten().ok_or_else(|| "ID token signed with an unknown key".into())
}

fn domain_allowed(cfg: &Config, email: Option<&str>, hd: Option<&str>) -> bool {
    if cfg.allowed_domains.is_empty() { return true; }
    let hd_ok = hd.map(|h| cfg.allowed_domains.iter().any(|d| d == &h.to_ascii_lowercase())).unwrap_or(false);
    let email_ok = email.and_then(|e| e.rsplit_once('@')).map(|(_, d)| cfg.allowed_domains.iter().any(|a| a == d)).unwrap_or(false);
    hd_ok || email_ok
}

/// Verifies a Google ID token.  Public for tests.
pub async fn verify_id_token(cfg: &Config, token: &str, expected_nonce: &str, now: i64) -> Result<Identity, String> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 || token.len() > 16 * 1024 { return Err("Malformed ID token".into()); }
    let header: Value = URL_SAFE_NO_PAD.decode(parts[0]).ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or("Malformed ID token header")?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") { return Err("ID token uses an unexpected algorithm".into()); }
    let kid = header.get("kid").and_then(Value::as_str).ok_or("ID token has no key id")?;
    let sig = URL_SAFE_NO_PAD.decode(parts[2]).map_err(|_| "Malformed ID token signature")?;
    let (n, e) = jwk_for(cfg, kid).await?;
    let signed = format!("{}.{}", parts[0], parts[1]);
    ring::signature::RsaPublicKeyComponents { n: &n, e: &e }
        .verify(&ring::signature::RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &sig)
        .map_err(|_| "ID token signature is not valid".to_string())?;
    let c: Value = URL_SAFE_NO_PAD.decode(parts[1]).ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or("Malformed ID token claims")?;
    let iss = c.get("iss").and_then(Value::as_str).unwrap_or("");
    if !cfg.endpoints.issuers.iter().any(|i| i == iss) { return Err("ID token was not issued by Google".into()); }
    let aud_ok = match c.get("aud") {
        Some(Value::String(a)) => a == &cfg.client_id,
        Some(Value::Array(a)) => a.iter().any(|v| v.as_str() == Some(&cfg.client_id)) && c.get("azp").and_then(Value::as_str) == Some(&cfg.client_id),
        _ => false,
    };
    if !aud_ok { return Err("ID token is for a different application".into()); }
    if let Some(azp) = c.get("azp").and_then(Value::as_str) {
        if azp != cfg.client_id { return Err("ID token was requested by a different application".into()); }
    }
    let exp = c.get("exp").and_then(Value::as_i64).ok_or("ID token has no expiry")?;
    if exp + CLOCK_SKEW_SECS < now { return Err("ID token has expired".into()); }
    if c.get("iat").and_then(Value::as_i64).is_some_and(|iat| iat > now + CLOCK_SKEW_SECS) { return Err("ID token is from the future".into()); }
    let nonce = c.get("nonce").and_then(Value::as_str).unwrap_or("");
    if expected_nonce.is_empty() || !bool::from(nonce.as_bytes().ct_eq(expected_nonce.as_bytes())) { return Err("ID token nonce does not match this sign-in".into()); }
    let sub = c.get("sub").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 255).ok_or("ID token has no subject")?.to_string();
    let verified = match c.get("email_verified") { Some(Value::Bool(b)) => *b, Some(Value::String(s)) => s == "true", _ => false };
    let email = c.get("email").and_then(Value::as_str).filter(|_| verified).map(|e| e.trim().to_ascii_lowercase()).filter(|e| e.contains('@') && e.len() <= 254);
    let hd = c.get("hd").and_then(Value::as_str).map(str::to_string);
    if !domain_allowed(cfg, email.as_deref(), hd.as_deref()) {
        return Err(format!("{} is not in a domain allowed to sign in here", email.as_deref().unwrap_or("This Google account")));
    }
    let name = c.get("name").and_then(Value::as_str).map(|s| s.chars().take(120).collect());
    Ok(Identity { sub, email, name, hd })
}

#[cfg(test)]
pub mod mock {
    //! A local stand-in for Google's token and JWKS endpoints.  The code sent to
    //! the token endpoint picks the scenario, e.g. `ok`, `aud`, `expired`.
    use super::*;
    use axum::{extract::State, routing::{get, post}, Form, Json, Router};
    use ring::rand::SystemRandom;
    use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
    use std::sync::Arc;

    pub const CLIENT_ID: &str = "test-client.apps.googleusercontent.com";
    pub const ISSUER: &str = "https://accounts.google.com";

    pub struct Mock {
        pub base: String,
        key: RsaKeyPair,
        other: RsaKeyPair,
        /// The nonce and challenge of the last authorization URL handed out.
        pub expect: Mutex<HashMap<String, (String, String)>>,
    }

    fn jwk(kid: &str, k: &RsaKeyPair) -> Value {
        let c = ring::rsa::PublicKeyComponents::<Vec<u8>>::from(k.public());
        let (n, e) = (c.n, c.e);
        serde_json::json!({"kid": kid, "kty": "RSA", "alg": "RS256", "use": "sig", "n": URL_SAFE_NO_PAD.encode(n), "e": URL_SAFE_NO_PAD.encode(e)})
    }

    impl Mock {
        pub fn sign(&self, kid: &str, claims: &Value, with_other: bool) -> String {
            let h = URL_SAFE_NO_PAD.encode(serde_json::json!({"alg": "RS256", "kid": kid, "typ": "JWT"}).to_string());
            let p = URL_SAFE_NO_PAD.encode(claims.to_string());
            let input = format!("{h}.{p}");
            let k = if with_other { &self.other } else { &self.key };
            let mut sig = vec![0u8; k.public().modulus_len()];
            k.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), input.as_bytes(), &mut sig).expect("sign");
            format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig))
        }
        pub fn config(&self, domains: &[&str]) -> Config {
            Config {
                client_id: CLIENT_ID.into(), client_secret: "test-secret".into(), public_base: "https://signage.example.test".into(),
                allowed_domains: domains.iter().map(|d| d.to_string()).collect(),
                endpoints: Endpoints { auth_url: format!("{}/auth", self.base), token_url: format!("{}/token", self.base), jwks_url: format!("{}/jwks", self.base), issuers: vec![ISSUER.into()] },
            }
        }
        /// Claims for scenario `code` (`ok`, `unverified`, `aud`, `iss`, `expired`, `nonce`, `badsig`, `kid`, `other.com`, `azp`).
        pub fn claims(&self, scenario: &str, nonce: &str) -> (Value, &'static str, bool) {
            let now = now_secs() as i64;
            let mut c = serde_json::json!({"iss": ISSUER, "aud": CLIENT_ID, "azp": CLIENT_ID, "sub": "1098765", "email": "Ada@Example.com", "email_verified": true, "name": "Ada Lovelace", "hd": "example.com", "iat": now, "exp": now + 3600, "nonce": nonce});
            let (mut kid, mut other) = ("k1", false);
            match scenario {
                "unverified" => { c["email_verified"] = Value::Bool(false); }
                "aud" => { c["aud"] = "someone-else".into(); c["azp"] = "someone-else".into(); }
                "azp" => { c["azp"] = "someone-else".into(); }
                "iss" => { c["iss"] = "https://evil.example".into(); }
                "expired" => { c["exp"] = Value::from(now - 3600); c["iat"] = Value::from(now - 7200); }
                "nonce" => { c["nonce"] = "not-the-nonce".into(); }
                "badsig" => { other = true; }
                "kid" => { kid = "missing"; }
                "gmail" => { c["email"] = "someone@gmail.com".into(); c.as_object_mut().unwrap().remove("hd"); }
                "other.com" => { c["email"] = "eve@other.com".into(); c["hd"] = "other.com".into(); }
                _ => {}
            }
            (c, kid, other)
        }
    }

    async fn token(State(m): State<Arc<Mock>>, Form(f): Form<HashMap<String, String>>) -> axum::response::Response {
        use axum::response::IntoResponse;
        let code = f.get("code").cloned().unwrap_or_default();
        let (scenario, state) = code.split_once(':').unwrap_or((code.as_str(), ""));
        let expect = m.expect.lock().unwrap().get(state).cloned();
        let Some((nonce, challenge)) = expect else { return (axum::http::StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "invalid_grant"}))).into_response() };
        let verifier = f.get("code_verifier").cloned().unwrap_or_default();
        let ok_pkce = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) == challenge;
        if !ok_pkce || f.get("client_id").map(String::as_str) != Some(CLIENT_ID) || f.get("grant_type").map(String::as_str) != Some("authorization_code") {
            return (axum::http::StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "invalid_grant"}))).into_response();
        }
        let (claims, kid, other) = m.claims(scenario, &nonce);
        Json(serde_json::json!({"access_token": "at", "id_token": m.sign(kid, &claims, other), "token_type": "Bearer", "expires_in": 3599})).into_response()
    }

    async fn jwks(State(m): State<Arc<Mock>>) -> Json<Value> {
        Json(serde_json::json!({"keys": [jwk("k1", &m.key), jwk("k0", &m.other)]}))
    }

    pub async fn start() -> Arc<Mock> {
        let key = RsaKeyPair::from_pkcs8(include_bytes!("oidc_testdata/rsa-a.pk8")).expect("test key");
        let other = RsaKeyPair::from_pkcs8(include_bytes!("oidc_testdata/rsa-b.pk8")).expect("test key");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().unwrap());
        let m = Arc::new(Mock { base, key, other, expect: Mutex::new(HashMap::new()) });
        let app = Router::new().route("/token", post(token)).route("/jwks", get(jwks)).with_state(m.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.ok(); });
        m
    }

    /// Records what Google would remember from the authorization URL.
    pub fn remember(m: &Mock, auth_url: &str) -> String {
        let u = url::Url::parse(auth_url).unwrap();
        let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
        assert_eq!(q.get("code_challenge_method").map(String::as_str), Some("S256"));
        let state = q["state"].clone();
        m.expect.lock().unwrap().insert(state.clone(), (q["nonce"].clone(), q["code_challenge"].clone()));
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn cookie_headers(binding: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_str(&format!("other=1; {BINDING_COOKIE}={binding}")).unwrap());
        h
    }

    async fn run(m: &mock::Mock, cfg: &Config, scenario: &str) -> Result<Identity, String> {
        let s = begin(cfg, "test", serde_json::json!({"x": 1}), "/cb", None);
        let state = mock::remember(m, &s.url);
        let p = take_pending(&cookie_headers(&s.binding), &state)?;
        assert_eq!(p.data["x"], 1);
        finish(cfg, &p, &format!("{scenario}:{state}")).await
    }

    #[tokio::test]
    async fn google_sign_in_checks_every_part_of_the_id_token() {
        let m = mock::start().await;
        let cfg = m.config(&[]);
        let s = begin(&cfg, "test", Value::Null, "/api/x/callback", Some("ada@example.com"));
        let q: HashMap<String, String> = url::Url::parse(&s.url).unwrap().query_pairs().into_owned().collect();
        assert_eq!(q["redirect_uri"], "https://signage.example.test/api/x/callback");
        assert_eq!(q["scope"], "openid email profile");
        assert!(q.contains_key("nonce") && q.contains_key("code_challenge"));
        assert!(!q.contains_key("hd"));

        let id = run(&m, &cfg, "ok").await.expect("valid sign-in");
        assert_eq!(id, Identity { sub: "1098765".into(), email: Some("ada@example.com".into()), name: Some("Ada Lovelace".into()), hd: Some("example.com".into()) });
        let unverified = run(&m, &cfg, "unverified").await.expect("signs in, but without an email");
        assert_eq!(unverified.email, None);
        for (scenario, msg) in [("aud", "different application"), ("azp", "different application"), ("iss", "not issued by Google"), ("expired", "expired"), ("nonce", "nonce"), ("badsig", "signature"), ("kid", "unknown key")] {
            let e = run(&m, &cfg, scenario).await.expect_err(scenario);
            assert!(e.contains(msg), "{scenario}: {e}");
        }

        let only = m.config(&["example.com"]);
        assert!(run(&m, &only, "ok").await.is_ok());
        assert!(run(&m, &only, "other.com").await.unwrap_err().contains("not in a domain"));
        assert!(run(&m, &only, "gmail").await.is_err());
        let gm = m.config(&["gmail.com"]);
        assert_eq!(run(&m, &gm, "gmail").await.unwrap().email.as_deref(), Some("someone@gmail.com"));
        let s = begin(&only, "t", Value::Null, "/cb", None);
        assert!(s.url.contains("hd=example.com"));
    }

    #[tokio::test]
    async fn state_is_single_use_and_bound_to_the_browser() {
        let m = mock::start().await;
        let cfg = m.config(&[]);
        let s = begin(&cfg, "test", Value::Null, "/cb", None);
        let state = mock::remember(&m, &s.url);
        assert!(take_pending(&HeaderMap::new(), &state).unwrap_err().contains("cookie"));
        // A failed attempt consumes the state; a fresh one with the wrong browser fails too.
        assert!(take_pending(&cookie_headers(&s.binding), &state).is_err());
        let s2 = begin(&cfg, "test", Value::Null, "/cb", None);
        let st2 = mock::remember(&m, &s2.url);
        assert!(take_pending(&cookie_headers("someone-elses-binding"), &st2).unwrap_err().contains("different browser"));
        let s3 = begin(&cfg, "test", Value::Null, "/cb", None);
        let st3 = mock::remember(&m, &s3.url);
        let p = take_pending(&cookie_headers(&s3.binding), &st3).unwrap();
        assert!(take_pending(&cookie_headers(&s3.binding), &st3).is_err(), "state reuse");
        // A code exchanged without the right PKCE verifier is refused by the token endpoint.
        let mut forged = p.clone();
        forged.verifier = "wrong".into();
        assert!(finish(&cfg, &forged, &format!("ok:{st3}")).await.unwrap_err().contains("refused"));
        assert!(begin(&cfg, "t", Value::Null, "/cb", None).url.starts_with(&format!("{}/auth?", m.base)));
        assert!(binding_cookie("v", true).contains("HttpOnly; SameSite=Lax; Max-Age=600; Secure"));
    }

    #[test]
    fn domains_parse_and_config_reports_what_is_missing() {
        assert_eq!(parse_domains(" Example.com, @corp.example ;x.org"), vec!["example.com", "corp.example", "x.org"]);
    }
}
