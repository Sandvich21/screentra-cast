//! Admin SDK Directory API client: service-account JWT, subject impersonation,
//! `users.list` paging, token refresh and backoff. Tests point it at a local server.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::rand::SystemRandom;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const SCOPE: &str = "https://www.googleapis.com/auth/admin.directory.user.readonly";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const DIRECTORY_URL: &str = "https://admin.googleapis.com/admin/directory/v1";
const MAX_ATTEMPTS: u32 = 5;

#[derive(Clone, Debug)]
pub struct Account {
    pub client_email: String,
    pub private_key: String,
}

#[derive(Clone, Debug)]
pub struct RawUser {
    pub id: String,
    pub primary_email: String,
    pub display_name: String,
    pub department: Option<String>,
    pub org_unit: Option<String>,
    pub suspended: bool,
    pub archived: bool,
}

impl RawUser {
    /// Suspended and archived accounts are not offered on a kiosk.
    pub fn active(&self) -> bool {
        !self.suspended
            && !self.archived
            && !self.id.is_empty()
            && !self.primary_email.is_empty()
            && !self.display_name.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct UserPage {
    pub users: Vec<RawUser>,
    pub next_page_token: Option<String>,
}

#[derive(Debug)]
pub struct DirError {
    pub message: String,
    pub retryable: bool,
    pub unauthorized: bool,
    pub retry_after: Option<String>,
}

fn err(message: impl Into<String>) -> DirError {
    DirError {
        message: message.into(),
        retryable: false,
        unauthorized: false,
        retry_after: None,
    }
}

fn retryable(message: impl Into<String>, retry_after: Option<String>) -> DirError {
    DirError {
        message: message.into(),
        retryable: true,
        unauthorized: false,
        retry_after,
    }
}

/// How long to wait before the next try. `Retry-After: 0` waits nothing (tests);
/// a missing header backs off from 200 ms.
pub fn retry_delay(attempt: u32, retry_after: Option<&str>) -> Duration {
    if let Some(secs) = retry_after.and_then(|h| h.trim().parse::<u64>().ok()) {
        return Duration::from_secs(secs.min(60));
    }
    Duration::from_millis(200u64.saturating_mul(1u64 << attempt.min(5)))
}

/// `customer` blank means the impersonated admin's account (`my_customer`).
/// A value with a dot is a domain; anything else is a customer id.
pub fn customer_query(raw: Option<&str>) -> Result<CustomerQuery, String> {
    let s = raw.unwrap_or("").trim();
    if s.is_empty() {
        return Ok(CustomerQuery::Customer("my_customer".into()));
    }
    if s.len() > 253
        || s.chars().any(|c| {
            c.is_control() || c.is_whitespace() || c == '@' || c == '/' || c == '?' || c == '&'
        })
    {
        return Err(
            "Enter a Workspace domain (example.com) or a customer id, with no spaces".into(),
        );
    }
    if s.contains('.')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && !s.starts_with('.')
        && !s.ends_with('.')
    {
        return Ok(CustomerQuery::Domain(s.to_ascii_lowercase()));
    }
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Ok(CustomerQuery::Customer(s.to_string()));
    }
    Err("That customer or domain is not a value Google accepts".into())
}

#[derive(Clone, Debug, PartialEq)]
pub enum CustomerQuery {
    Customer(String),
    Domain(String),
}

pub fn parse_service_account(text: &str) -> Result<Account, String> {
    if text.len() > 100_000 {
        return Err("That file is too big to be a service account key".into());
    }
    let v: Value =
        serde_json::from_str(text).map_err(|_| "That is not a valid JSON key file".to_string())?;
    if v.get("type").and_then(Value::as_str) != Some("service_account") {
        return Err("This is not a service account key. In Google Cloud, create a JSON key for a service account.".into());
    }
    let client_email = v["client_email"].as_str().unwrap_or("").trim().to_string();
    let private_key = v["private_key"].as_str().unwrap_or("").to_string();
    if client_email.is_empty()
        || !client_email.contains('@')
        || client_email.len() > 254
        || private_key.is_empty()
    {
        return Err("The key file is missing client_email or private_key".into());
    }
    let _ = rsa_key(&private_key)?;
    Ok(Account {
        client_email,
        private_key,
    })
}

fn rsa_key(pem: &str) -> Result<RsaKeyPair, String> {
    use base64::engine::general_purpose::STANDARD;
    let body: String = pem
        .lines()
        .filter(|l| !l.trim_start().starts_with("-----"))
        .map(str::trim)
        .collect();
    let der = STANDARD
        .decode(body.as_bytes())
        .map_err(|_| "The private key in the file is not readable".to_string())?;
    RsaKeyPair::from_pkcs8(&der)
        .map_err(|_| "The private key in the file is not a usable RSA key".to_string())
}

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn sign_jwt(account: &Account, subject: &str, audience: &str) -> Result<String, DirError> {
    let key = rsa_key(&account.private_key).map_err(err)?;
    let iat = chrono::Utc::now().timestamp();
    let header = b64(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = json!({
        "iss": account.client_email,
        "sub": subject,
        "scope": SCOPE,
        "aud": audience,
        "iat": iat,
        "exp": iat + 3600
    });
    let claims_b = b64(claims.to_string().as_bytes());
    let input = format!("{header}.{claims_b}");
    let mut sig = vec![0u8; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        input.as_bytes(),
        &mut sig,
    )
    .map_err(|_| err("Could not sign the Google request with the service account key"))?;
    Ok(format!("{input}.{}", b64(&sig)))
}

#[cfg(test)]
static TEST_URLS: Mutex<Option<(String, String)>> = Mutex::new(None);

#[cfg(test)]
pub fn set_endpoints_for_test(urls: Option<(String, String)>) {
    *TEST_URLS.lock().unwrap_or_else(|e| e.into_inner()) = urls;
}

fn endpoints() -> (String, String) {
    #[cfg(test)]
    if let Some(urls) = TEST_URLS.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return urls;
    }
    (TOKEN_URL.to_string(), DIRECTORY_URL.to_string())
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

pub struct GoogleClient {
    account: Account,
    subject: String,
    customer: CustomerQuery,
    token: Mutex<Option<(String, Instant)>>,
}

impl GoogleClient {
    pub fn new(account: Account, subject: String, customer: CustomerQuery) -> Self {
        Self {
            account,
            subject,
            customer,
            token: Mutex::new(None),
        }
    }

    fn clear_token(&self) {
        if let Ok(mut g) = self.token.lock() {
            *g = None;
        }
    }

    async fn access_token(&self) -> Result<String, DirError> {
        if let Some((token, until)) = self.token.lock().ok().and_then(|g| g.clone()) {
            if until > Instant::now() {
                return Ok(token);
            }
        }
        let (token_url, _) = endpoints();
        let jwt = sign_jwt(&self.account, &self.subject, &token_url)?;
        let body = format!(
            "grant_type={}&assertion={}",
            urlencoding::encode("urn:ietf:params:oauth:grant-type:jwt-bearer"),
            urlencoding::encode(&jwt)
        );
        let mut attempt = 0u32;
        loop {
            let resp = http()
                .post(&token_url)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(body.clone())
                .send()
                .await
                .map_err(|e| {
                    retryable(format!("Could not reach Google: {}", e.without_url()), None)
                })?;
            let status = resp.status();
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let v: Value = resp.json().await.unwrap_or(Value::Null);
            if status.is_success() {
                let token = v["access_token"]
                    .as_str()
                    .ok_or_else(|| retryable("Google sent no access token", None))?
                    .to_string();
                let ttl = v["expires_in"]
                    .as_u64()
                    .unwrap_or(3600)
                    .saturating_sub(120)
                    .max(30);
                if let Ok(mut g) = self.token.lock() {
                    *g = Some((token.clone(), Instant::now() + Duration::from_secs(ttl)));
                }
                return Ok(token);
            }
            let why = google_message(&v, status.as_u16());
            let transient = status.as_u16() == 429 || status.is_server_error();
            if transient && attempt + 1 < MAX_ATTEMPTS {
                let delay = retry_delay(attempt, retry_after.as_deref());
                attempt += 1;
                tokio::time::sleep(delay).await;
                continue;
            }
            let message = if status.as_u16() == 401 || status.as_u16() == 403 {
                format!("Google refused the service account ({status}). Check the JSON key, the admin email, and domain-wide delegation for {SCOPE}. {why}")
            } else {
                format!("Google refused the service account ({status}): {why}")
            };
            return Err(if transient {
                retryable(message, retry_after)
            } else {
                err(message)
            });
        }
    }

    async fn fetch_page(
        &self,
        bearer: &str,
        page_token: Option<&str>,
    ) -> Result<UserPage, DirError> {
        let (_, base) = endpoints();
        let mut url = format!("{}/users?maxResults=500&fields={}", base.trim_end_matches('/'), urlencoding::encode("users(id,primaryEmail,name/fullName,orgUnitPath,organizations,suspended,archived),nextPageToken"));
        match &self.customer {
            CustomerQuery::Customer(c) => {
                url.push_str(&format!("&customer={}", urlencoding::encode(c)))
            }
            CustomerQuery::Domain(d) => {
                url.push_str(&format!("&domain={}", urlencoding::encode(d)))
            }
        }
        if let Some(token) = page_token {
            if token.len() > 2048 || token.chars().any(char::is_control) {
                return Err(err("Google sent a page token this server will not follow"));
            }
            url.push_str(&format!("&pageToken={}", urlencoding::encode(token)));
        }
        let resp = http()
            .get(url)
            .bearer_auth(bearer)
            .send()
            .await
            .map_err(|e| retryable(format!("Could not reach Google: {}", e.without_url()), None))?;
        let status = resp.status();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        if status.as_u16() == 401 {
            return Err(DirError {
                message: "Google did not accept the access token".into(),
                retryable: true,
                unauthorized: true,
                retry_after,
            });
        }
        if !status.is_success() {
            let why = google_message(&v, status.as_u16());
            let transient = status.as_u16() == 429 || status.is_server_error();
            let message = match status.as_u16() {
                403 => format!("Google refused directory access (403). In the Admin console, authorize this service account for {SCOPE}. {why}"),
                400 => format!("Google rejected the directory request (400). Check the customer or domain. {why}"),
                s => format!("Google directory request failed ({s}): {why}"),
            };
            return Err(if transient {
                retryable(message, retry_after)
            } else {
                err(message)
            });
        }
        Ok(parse_user_page(&v))
    }
}

fn google_message(v: &Value, status: u16) -> String {
    let raw = v["error"]["message"]
        .as_str()
        .or_else(|| v["error_description"].as_str())
        .or_else(|| v["error"].as_str())
        .unwrap_or(if status == 0 {
            "no response"
        } else {
            "no reason given"
        });
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).take(300).collect();
    if cleaned.to_ascii_lowercase().contains("private_key") || cleaned.contains("BEGIN PRIVATE") {
        return "Google rejected the key".into();
    }
    cleaned
}

pub fn parse_user_page(v: &Value) -> UserPage {
    let users = v["users"]
        .as_array()
        .map(|rows| rows.iter().filter_map(parse_user).collect())
        .unwrap_or_default();
    let next = v["nextPageToken"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    UserPage {
        users,
        next_page_token: next,
    }
}

fn parse_user(v: &Value) -> Option<RawUser> {
    let id = v["id"]
        .as_str()
        .unwrap_or("")
        .trim()
        .chars()
        .take(128)
        .collect::<String>();
    let primary_email = v["primaryEmail"].as_str().unwrap_or("").trim().to_string();
    if id.is_empty() || primary_email.is_empty() || primary_email.len() > 254 {
        return None;
    }
    let named = v["name"]["fullName"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let display_name = named
        .unwrap_or(primary_email.as_str())
        .chars()
        .take(200)
        .collect::<String>();
    let department = v["organizations"].as_array().and_then(|orgs| {
        let primary = orgs
            .iter()
            .find(|o| o["primary"].as_bool() == Some(true))
            .or_else(|| orgs.first());
        primary
            .and_then(|o| o["department"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(200).collect())
    });
    let org_unit = v["orgUnitPath"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(400).collect());
    Some(RawUser {
        id,
        primary_email,
        display_name,
        department,
        org_unit,
        suspended: v["suspended"].as_bool().unwrap_or(false),
        archived: v["archived"].as_bool().unwrap_or(false),
    })
}

pub trait DirectorySource: Send + Sync {
    fn list_page<'a>(
        &'a self,
        page_token: Option<String>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<UserPage, DirError>> + Send + 'a>>;
}

impl DirectorySource for GoogleClient {
    fn list_page<'a>(
        &'a self,
        page_token: Option<String>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<UserPage, DirError>> + Send + 'a>>
    {
        Box::pin(async move {
            let mut refreshed = false;
            let mut attempt = 0u32;
            loop {
                let token = self.access_token().await?;
                match self.fetch_page(&token, page_token.as_deref()).await {
                    Ok(page) => return Ok(page),
                    Err(e) if e.unauthorized && !refreshed => {
                        self.clear_token();
                        refreshed = true;
                    }
                    Err(e) if e.retryable && attempt + 1 < MAX_ATTEMPTS => {
                        let delay = retry_delay(attempt, e.retry_after.as_deref());
                        attempt += 1;
                        tokio::time::sleep(delay).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        })
    }
}

/// Every active user, following `nextPageToken`. A repeated token stops the walk
/// so a bad server cannot loop forever. Suspended and archived users are dropped.
pub async fn pull_users(source: &impl DirectorySource) -> Result<Vec<RawUser>, DirError> {
    let mut token: Option<String> = None;
    let mut seen = std::collections::HashSet::new();
    let mut by_id: std::collections::HashMap<String, RawUser> = std::collections::HashMap::new();
    let mut unfinished = false;
    for _ in 0..2_000 {
        let page = source.list_page(token.clone()).await?;
        for user in page.users {
            if user.active() {
                by_id.insert(user.id.clone(), user);
            }
        }
        match page.next_page_token {
            Some(next) if seen.insert(next.clone()) => {
                token = Some(next);
                unfinished = true;
            }
            _ => {
                unfinished = false;
                break;
            }
        }
    }
    if unfinished {
        return Err(err(
            "The directory has more pages than this server will read in one sync",
        ));
    }
    let mut users: Vec<RawUser> = by_id.into_values().collect();
    users.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
            .then(a.primary_email.cmp(&b.primary_email))
    });
    Ok(users)
}
