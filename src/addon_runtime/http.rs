//! HTTP surface of the widget runtime.
//!
//! * `GET /addon-assets/{id}/{digest}/{*path}` — verified, content-addressed widget
//!   files (open like the other static assets: an iframe with a null origin cannot
//!   carry a session cookie or bearer token).
//! * `GET /api/addons/{id}/widget` — descriptor the host shell mounts widgets from
//!   (authenticated like every `/api/` route).
//! * `GET /api/addons/{id}/data/{channel}?name=value…` — the data gateway
//!   (authenticated; the pre-existing scaffold route, answered by the gateway when
//!   the runtime is enabled and 404 otherwise).
//!
//! * `GET /api/addons/{id}/public` and `/api/addons/{id}/public/{channel}` (Phase 3, open) — the
//!   public provider channels of first-party add-ons (weather), see [`serve_public_data`].
//!
//! The runtime is on by default since Phase 3; with `SCREENTRA_CAST_ADDON_WIDGETS=0` every one of
//! these answers exactly what it answered before Phase 2a (404) without touching the disk.

use super::assets::{permissions_policy, AddonLoader, LiveTrust, WIDGET_CSP};
use super::gateway::{Gateway, GatewayConfig};
use super::provider::{default_helper_path, ProviderConfig, ProviderHost, ENV_PROVIDERS};
use super::cgroup::CgroupManager;
use super::net::Fetcher;
use super::service::{default_launch_path, ServiceConfig, Supervisor, ENV_NET_LOOPBACK, ENV_RUN_DIR, ENV_SERVICES};
use super::secrets::FileSecrets;
use super::{flag_default_on, flag_enabled, kill_file_path, RuntimeError, ENV_WIDGETS};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub struct Runtime {
    pub gateway: Gateway,
    kill_file: std::path::PathBuf,
    /// Phase 2c: the service-tier supervisor (only with `SCREENTRA_CAST_ADDON_SERVICES`).
    services: Option<Arc<Supervisor>>,
}

impl Runtime {
    pub fn new(gateway: Gateway, kill_file: std::path::PathBuf) -> Runtime {
        Runtime { gateway, kill_file, services: None }
    }

    pub fn with_services(mut self, supervisor: Arc<Supervisor>) -> Runtime {
        self.services = Some(supervisor);
        self
    }

    pub fn services(&self) -> Option<&Arc<Supervisor>> {
        self.services.as_ref()
    }

    pub fn loader(&self) -> &AddonLoader {
        self.gateway.loader()
    }

    /// Start the periodic sweep + scheduler task when providers are on (needs a tokio runtime; otherwise a no-op).
    pub fn start_background(self: Arc<Self>) {
        if self.gateway.provider_host().is_none() && self.services.is_none() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        let weak = Arc::downgrade(&self);
        drop(self);
        handle.spawn(async move {
            let scheduler = super::scheduler::Scheduler::default();
            loop {
                tokio::time::sleep(super::scheduler::TICK).await;
                let Some(rt) = weak.upgrade() else { return };
                if crate::maintenance::writes_paused() {
                    continue;
                }
                if rt.killed() {
                    rt.stop_all().await;
                    continue;
                }
                rt.enforce(Utc::now()).await;
                if let Some(s) = rt.services() {
                    let r = s.reconcile(rt.loader(), Utc::now()).await;
                    for e in &r.errors {
                        log::warn!("add-on service reconcile: {e}");
                    }
                }
                let _ = crate::advisory_lock::try_with_configured_job_lock(
                    crate::advisory_lock::JOB_ADDON_SCHEDULER,
                    || scheduler.tick(&rt.gateway, Utc::now(), Instant::now()),
                )
                .await;
            }
        });
    }

    /// Kill switch reached: stop everything that runs.
    pub async fn stop_all(&self) {
        if let Some(host) = self.gateway.provider_host() {
            host.stop_all().await;
        }
        if let Some(s) = &self.services {
            s.stop_all().await;
        }
    }

    /// Stop everything this runtime runs for one add-on (provider helpers; service components too once supervised).
    /// Called by the admin disable / remove / approval-revoke handlers so a change takes effect at once rather than
    /// at the next sweep.  Cheap and a no-op when nothing runs.
    pub async fn stop_addon(&self, addon_id: &str) {
        if let Some(host) = self.gateway.provider_host() {
            host.stop_addon(addon_id).await;
        }
        if let Some(s) = &self.services {
            s.stop_addon(addon_id).await;
        }
    }

    /// Enforcement sweep: stop anything whose add-on is no longer active, was updated (different package digest) or
    /// lost its approval.  Used after every admin mutation that can change that (revocation reconcile, rollback,
    /// upload) and periodically.  Returns how many provider helpers were stopped.
    pub async fn enforce(&self, now: chrono::DateTime<Utc>) -> usize {
        let mut stopped = 0;
        if let Some(s) = &self.services {
            stopped += s.prune(self.loader(), now).await.len();
        }
        if let Some(host) = self.gateway.provider_host() {
            for key in host.live_keys() {
                let keep = match self.loader().load_active(&key.addon_id, now) {
                    Ok(a) => a.record.manifest_sha256 == key.digest && a.grant.has_approval(crate::addon_pkg::store::APPROVAL_PROVIDERS),
                    Err(_) => false,
                };
                if !keep {
                    host.stop_key(&key).await;
                    stopped += 1;
                }
            }
        }
        stopped
    }

    /// Global kill switch: the flag file exists.
    pub fn killed(&self) -> bool {
        self.kill_file.exists()
    }
}

static RUNTIME: OnceLock<Option<Arc<Runtime>>> = OnceLock::new();

/// The process-wide runtime, built on first use iff the opt-in flag is set.
pub fn global() -> Option<&'static Arc<Runtime>> {
    RUNTIME
        .get_or_init(|| {
            // On by default since Phase 3 (the bundled first-party add-ons replace core features).  The unit
            // test binary keeps the old opt-in behaviour so no test ever builds the global runtime over the
            // real data dir or kill file by accident.
            let on = |v: Option<&str>| if cfg!(test) { flag_enabled(v) } else { flag_default_on(v) };
            if !on(std::env::var(ENV_WIDGETS).ok().as_deref()) {
                return None;
            }
            let store = crate::addon_pkg_host::store();
            let trust = Arc::new(LiveTrust::new(
                Box::new(|now| crate::addon_pkg_host::load_trust(now)),
                Duration::from_secs(5),
            ));
            let loader = Arc::new(AddonLoader::new(store, trust));
            // Phase 4: the traffic add-on's slots fall back to the core's old environment variables.
            let secrets = Arc::new(super::secrets::LegacyEnvSecrets::new(FileSecrets::new(crate::addons::data_dir().join("addon-secrets"))));
            let mut gateway = Gateway::new(loader, Fetcher::system(), secrets, GatewayConfig::default());
            // Phase 2b: WASM providers run in the sandboxed helper process (on by default since Phase 3).
            if on(std::env::var(ENV_PROVIDERS).ok().as_deref()) {
                let helper = default_helper_path();
                if helper.is_file() {
                    gateway = gateway.with_provider_host(Arc::new(ProviderHost::new(ProviderConfig::new(helper))));
                    log::info!("add-on WASM providers enabled ({ENV_PROVIDERS})");
                } else {
                    log::error!("{ENV_PROVIDERS} is set but the add-on host helper is missing; provider channels stay off");
                }
            }
            log::info!("add-on widget runtime enabled ({ENV_WIDGETS})");
            let mut runtime = Runtime::new(gateway, kill_file_path());
            // Phase 2c: service-tier components, behind a third opt-in flag.
            if flag_enabled(std::env::var(ENV_SERVICES).ok().as_deref()) {
                let launch = default_launch_path();
                if launch.is_file() {
                    let run_dir = std::env::var(ENV_RUN_DIR).map(std::path::PathBuf::from).unwrap_or_else(|_| crate::addons::data_dir().join("addon-run"));
                    let mut cfg = ServiceConfig::new(launch, run_dir);
                    cfg.allow_loopback_targets = flag_enabled(std::env::var(ENV_NET_LOOPBACK).ok().as_deref());
                    let sup = Supervisor::new(cfg, CgroupManager::global());
                    let status = CgroupManager::global().status();
                    if status.enforced {
                        log::info!("add-on services enabled ({ENV_SERVICES}); cgroup limits enforced at {:?}", status.base);
                    } else {
                        log::warn!("add-on services enabled ({ENV_SERVICES}) WITHOUT cgroup limits (rlimit fallbacks only): {}", status.reason);
                    }
                    runtime = runtime.with_services(Arc::new(sup));
                } else {
                    log::error!("{ENV_SERVICES} is set but the launcher {} is missing; services stay off", launch.display());
                }
            }
            let runtime = Arc::new(runtime);
            runtime.clone().start_background();
            Some(runtime)
        })
        .as_ref()
}

fn plain(status: u16, code: &'static str) -> Response {
    let mut response = (StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), code).into_response();
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

fn error_response(error: &RuntimeError) -> Response {
    let body = serde_json::json!({ "error": error.code, "message": error.message });
    let mut response = (
        StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        axum::Json(body),
    )
        .into_response();
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn set(headers: &mut HeaderMap, name: &'static str, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(HeaderName::from_static(name), value);
    }
}

/// Serve one widget asset.  Audits nothing itself; an integrity failure is logged.
pub fn serve_asset(rt: &Runtime, id: &str, digest: &str, path: &str, request_headers: &HeaderMap) -> Response {
    if rt.killed() {
        return plain(503, "execution_off");
    }
    let addon = match rt.loader().load_active(id, Utc::now()) {
        Ok(a) => a,
        Err(e) => return error_response(&e),
    };
    let file = match addon.read_asset(digest, path) {
        Ok(f) => f,
        Err(e) => {
            if e.code == "integrity" {
                log::error!("add-on {id}: asset integrity failure for a request");
            }
            return error_response(&e);
        }
    };
    let etag = format!("\"{}\"", file.digest);
    let not_modified = request_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|candidate| candidate.trim().trim_start_matches("W/") == etag));
    let mut response = if not_modified {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        (StatusCode::OK, file.bytes).into_response()
    };
    let headers = response.headers_mut();
    if !not_modified {
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(file.content_type));
    }
    set(headers, "etag", &etag);
    // Content-addressed files are immutable; the HTML document is revalidated on every
    // load so a disabled, revoked or updated add-on stops being served immediately.
    set(
        headers,
        "cache-control",
        if file.is_html { "no-cache" } else { "public, max-age=31536000, immutable" },
    );
    set(headers, "content-security-policy", WIDGET_CSP);
    set(headers, "permissions-policy", &permissions_policy());
    set(headers, "x-content-type-options", "nosniff");
    set(headers, "referrer-policy", "no-referrer");
    set(headers, "x-frame-options", "SAMEORIGIN");
    set(headers, "cross-origin-opener-policy", "same-origin");
    // Module scripts requested by the null-origin document are CORS requests; the
    // files are non-secret and only served while the add-on is active.
    set(headers, "access-control-allow-origin", "*");
    response
}

pub fn serve_descriptor(rt: &Runtime, id: &str) -> Response {
    if rt.killed() {
        return plain(503, "execution_off");
    }
    match rt.loader().load_active(id, Utc::now()) {
        Ok(addon) => {
            let mut response = axum::Json(addon.descriptor()).into_response();
            response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Err(e) => error_response(&e),
    }
}

/// The public descriptor (Phase 3): only for packages signed by a live first-party key that declare at least
/// one `public` provider channel, and it lists only those channels.  Players (no session) use it to mount
/// the first-party widget frames that replaced built-in widgets.
pub fn serve_public_descriptor(rt: &Runtime, id: &str) -> Response {
    if rt.killed() {
        return plain(503, "execution_off");
    }
    match rt.loader().load_active(id, Utc::now()) {
        Ok(addon) => match addon.public_descriptor() {
            Some(d) => {
                let mut response = axum::Json(d).into_response();
                response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                response
            }
            None => error_response(&RuntimeError::new(404, "not_found", "add-on not found")),
        },
        // Do not tell an anonymous caller *why* an add-on is unavailable.
        Err(e) if e.status == 503 => error_response(&e),
        Err(_) => error_response(&RuntimeError::new(404, "not_found", "add-on not found")),
    }
}

fn parse_query(raw_query: Option<&str>) -> Result<BTreeMap<String, String>, RuntimeError> {
    let mut params = BTreeMap::new();
    if let Some(query) = raw_query {
        if query.len() > 2048 {
            return Err(RuntimeError::new(400, "bad_params", "query is too long"));
        }
        for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
            if params.insert(name.into_owned(), value.into_owned()).is_some() {
                return Err(RuntimeError::new(400, "bad_params", "duplicate parameter"));
            }
        }
    }
    Ok(params)
}

pub async fn serve_public_data(rt: &Runtime, id: &str, channel: &str, raw_query: Option<&str>) -> Response {
    serve_public_data_with_headers(rt, id, channel, raw_query, &HeaderMap::new()).await
}

pub async fn serve_public_data_with_headers(
    rt: &Runtime,
    id: &str,
    channel: &str,
    raw_query: Option<&str>,
    headers: &HeaderMap,
) -> Response {
    if rt.killed() {
        return plain(503, "execution_off");
    }
    let params = match parse_query(raw_query) {
        Ok(p) => p,
        Err(e) => return error_response(&e),
    };
    cached_channel_json(
        id,
        channel,
        true,
        raw_query.unwrap_or(""),
        headers,
        rt.gateway.request_public(id, channel, &params, Utc::now(), Instant::now()).await,
    )
}

pub async fn serve_data(rt: &Runtime, id: &str, channel: &str, raw_query: Option<&str>) -> Response {
    serve_data_with_headers(rt, id, channel, raw_query, &HeaderMap::new()).await
}

pub async fn serve_data_with_headers(
    rt: &Runtime,
    id: &str,
    channel: &str,
    raw_query: Option<&str>,
    headers: &HeaderMap,
) -> Response {
    if rt.killed() {
        return plain(503, "execution_off");
    }
    let params = match parse_query(raw_query) {
        Ok(p) => p,
        Err(e) => return error_response(&e),
    };
    cached_channel_json(
        id,
        channel,
        false,
        raw_query.unwrap_or(""),
        headers,
        rt.gateway.request(id, channel, &params, Utc::now(), Instant::now()).await,
    )
}

/// Largest image a public `image` channel answer may carry (decoded).
pub const MAX_PUBLIC_IMAGE_BYTES: usize = 4 * 1024 * 1024;

/// Phase 6: `GET /api/addons/{id}/public/{channel}/image` serves a public first-party channel whose answer is
/// `{"content_type": "image/png|jpeg|gif|webp", "base64": "…"}` as raw image bytes (what an `<img>` inside a
/// sandboxed frame can load under `img-src 'self'`).  Same gate as the JSON route (first-party signer, channel
/// marked public, gateway cache/rate limit); replaces the core's `/api/traffic/map.png`.
pub async fn serve_public_image(rt: &Runtime, id: &str, channel: &str, raw_query: Option<&str>) -> Response {
    if rt.killed() {
        return plain(503, "execution_off");
    }
    let params = match parse_query(raw_query) {
        Ok(p) => p,
        Err(e) => return error_response(&e),
    };
    image_response(rt.gateway.request_public(id, channel, &params, Utc::now(), Instant::now()).await)
}

/// Maps a channel answer to an image response (pure, tested without a runtime).
pub fn image_response(result: Result<super::gateway::ChannelResponse, RuntimeError>) -> Response {
    use base64::Engine as _;
    let response = match result {
        Ok(r) => r,
        // A provider that reports a missing key (`{"$error": "not_configured"}`) is a configuration problem.
        Err(e) if e.message.contains("(not_configured)") => return plain(503, "not_configured"),
        Err(e) => return error_response(&e),
    };
    let content_type = response.payload.get("content_type").and_then(serde_json::Value::as_str).unwrap_or("").to_ascii_lowercase();
    if !matches!(content_type.as_str(), "image/png" | "image/jpeg" | "image/gif" | "image/webp") {
        return plain(502, "not_an_image");
    }
    let Some(body) = response
        .payload
        .get("base64")
        .and_then(serde_json::Value::as_str)
        .filter(|b| b.len() <= MAX_PUBLIC_IMAGE_BYTES / 3 * 4 + 4)
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        .filter(|b| !b.is_empty() && b.len() <= MAX_PUBLIC_IMAGE_BYTES)
    else {
        return plain(502, "invalid_image");
    };
    let mut out = body.into_response();
    let h = out.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_str(&content_type).expect("static image type"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store, max-age=0"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    out
}

fn data_json(result: Result<super::gateway::ChannelResponse, RuntimeError>) -> Response {
    match result {
        Ok(response) => channel_json_response(&response, &HeaderMap::new()),
        Err(e) => error_response(&e),
    }
}

fn addon_cache_key(addon_id: &str, channel: &str, public: bool, query: &str) -> crate::response_cache::CacheKey {
    crate::response_cache::CacheKey::AddonChannel {
        addon_id: addon_id.to_string(),
        channel: channel.to_string(),
        public,
        query: query.to_string(),
    }
}

fn cached_channel_json(
    addon_id: &str,
    channel: &str,
    public: bool,
    query: &str,
    headers: &HeaderMap,
    result: Result<super::gateway::ChannelResponse, RuntimeError>,
) -> Response {
    let cache_key = addon_cache_key(addon_id, channel, public, query);
    match result {
        Ok(response) => {
            let body = serde_json::json!({
                "payload": response.payload, "stale": response.stale, "at": response.at,
            });
            let bytes = match serde_json::to_vec(&body) {
                Ok(bytes) => bytes,
                Err(_) => return error_response(&RuntimeError::new(500, "internal", "could not serialize channel payload")),
            };
            if let Some(entry) = crate::response_cache::lookup(&cache_key) {
                if entry.canonical_bytes == bytes {
                    return crate::response_cache::conditional_json_response_with_cache_control(
                        headers,
                        entry.canonical_bytes,
                        &entry.etag,
                        "no-store",
                    );
                }
            }
            let entry = crate::response_cache::store_canonical(
                cache_key,
                bytes,
                None,
                None,
                Some(addon_id.to_string()),
            );
            crate::response_cache::conditional_json_response_with_cache_control(
                headers,
                entry.canonical_bytes,
                &entry.etag,
                "no-store",
            )
        }
        Err(e) => {
            crate::response_cache::invalidate_addon(addon_id);
            error_response(&e)
        }
    }
}

#[cfg(test)]
pub(crate) fn channel_response_for_test(
    addon_id: &str,
    channel: &str,
    public: bool,
    query: &str,
    headers: &HeaderMap,
    payload: serde_json::Value,
    at: &str,
) -> Response {
    cached_channel_json(
        addon_id,
        channel,
        public,
        query,
        headers,
        Ok(super::gateway::ChannelResponse {
            payload,
            stale: false,
            at: at.to_string(),
        }),
    )
}

fn channel_json_response(response: &super::gateway::ChannelResponse, headers: &HeaderMap) -> Response {
    let body = serde_json::json!({
        "payload": response.payload, "stale": response.stale, "at": response.at,
    });
    match serde_json::to_vec(&body) {
        Ok(bytes) => {
            let etag = crate::response_cache::strong_etag(&bytes);
            crate::response_cache::conditional_json_response_with_cache_control(
                headers,
                bytes,
                &etag,
                "no-store",
            )
        }
        Err(_) => error_response(&RuntimeError::new(500, "internal", "could not serialize channel payload")),
    }
}

// ---- axum handlers (global runtime) -----------------------------------------

pub async fn asset_handler(
    axum::extract::Path((id, digest, path)): axum::extract::Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    match global() {
        Some(rt) => serve_asset(rt, &id, &digest, &path, &headers),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn descriptor_handler(axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    match global() {
        Some(rt) => serve_descriptor(rt, &id),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn public_descriptor_handler(axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    match global() {
        Some(rt) => serve_public_descriptor(rt, &id),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn public_data_handler(
    axum::extract::Path((id, channel)): axum::extract::Path<(String, String)>,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
    headers: HeaderMap,
) -> Response {
    match global() {
        Some(rt) => serve_public_data_with_headers(rt, &id, &channel, raw_query.as_deref(), &headers).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn public_image_handler(
    axum::extract::Path((id, channel)): axum::extract::Path<(String, String)>,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
) -> Response {
    match global() {
        Some(rt) => serve_public_image(rt, &id, &channel, raw_query.as_deref()).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `None` when the runtime is disabled so the caller can keep its old behavior.
pub async fn data_response(
    id: &str,
    channel: &str,
    raw_query: Option<&str>,
    headers: &HeaderMap,
) -> Option<Response> {
    let rt = global()?;
    Some(serve_data_with_headers(rt, id, channel, raw_query, headers).await)
}

/// Hook for the admin handlers: stop what runs for `id` (no-op while the runtime is off).
pub async fn stop_addon(id: &str) {
    if let Some(rt) = global() {
        rt.stop_addon(id).await;
    }
}

/// Called once at server start (inside the tokio runtime): builds the runtime if its flag is set so the scheduler and
/// the service supervisor run without waiting for a first request.  Does nothing (no disk, no task) otherwise.
pub fn init_background() {
    let _ = global();
}

/// Hook for the admin handlers: run the enforcement sweep (no-op while the runtime is off).
pub async fn enforce_now() {
    if let Some(rt) = global() {
        rt.enforce(Utc::now()).await;
    }
}
