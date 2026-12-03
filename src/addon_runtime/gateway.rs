//! The widget data gateway.
//!
//! A widget asks for `(channel, params)`.  The host checks, in order: the
//! add-on is active (enabled, granted, trusted, not revoked) → the channel is one
//! the signed manifest declares → the capability that channel needs is in the
//! grant → the parameters match the declaration → per-add-on request cap → fresh
//! cache → per-channel upstream interval → the SSRF-safe fetch (secret injected
//! host-side) → size/content-type/payload caps.  A failing upstream is answered
//! from the last good payload (`stale: true`) when there is one.

use super::assets::{ActiveAddon, AddonLoader};
use super::bus::ChannelBus;
use super::limits::{MinInterval, RateLimiter, TtlCache};
use super::net::{FetchError, FetchPlan, Fetcher};
use super::provider::{ProviderHost, ProviderKey};
use super::secrets::SecretStore;
use super::RuntimeError;
use crate::addon_pkg::store::APPROVAL_PROVIDERS;
use crate::addon_pkg::channels::{ChannelDecl, HttpChannel, ProviderChannel, SecretPlacement, PUBLISH_CAPABILITY};
use base64::Engine;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A payload delivered to a widget is at most this large (design 6.4: 256 KiB).
pub const MAX_PAYLOAD_BYTES: usize = 256 * 1024;
/// Phase 4: requests in one provider `fetch` batch (`{"batch": [...]}`, answered in order, ≤ 16 in flight).
pub const MAX_FETCH_BATCH: usize = 64;
const BATCH_CONCURRENCY: usize = 16;

#[derive(Debug, Clone)]
pub struct GatewayConfig {
    /// Data requests per add-on per minute (cache hits included).
    pub per_addon_rpm: u32,
    pub cache_max_entries: usize,
    pub cache_max_bytes: usize,
    /// A failed upstream is answered from a payload up to this old.
    pub stale_max_age: Duration,
    pub fetch_timeout: Duration,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        GatewayConfig {
            per_addon_rpm: 120,
            cache_max_entries: 2048,
            cache_max_bytes: 32 * 1024 * 1024,
            stale_max_age: Duration::from_secs(3600),
            fetch_timeout: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChannelResponse {
    pub payload: Value,
    pub stale: bool,
    /// RFC 3339 time the payload was fetched.
    pub at: String,
}

#[derive(Clone)]
struct Cached {
    payload: Value,
    at: String,
}

pub struct Gateway {
    loader: Arc<AddonLoader>,
    fetcher: Fetcher,
    secrets: Arc<dyn SecretStore>,
    provider_host: Option<Arc<ProviderHost>>,
    bus: Arc<ChannelBus>,
    config: GatewayConfig,
    requests: RateLimiter,
    intervals: MinInterval,
    cache: TtlCache<Cached>,
}

fn upstream_error(error: &FetchError) -> RuntimeError {
    let status = match error {
        FetchError::Blocked(_) => 502,
        FetchError::TooLarge => 502,
        FetchError::Timeout => 504,
        _ => 502,
    };
    // Never echo the URL, the address or the upstream body.
    RuntimeError::new(status, error.code(), "upstream request failed")
}

fn apply_secret(
    channel: &HttpChannel,
    secrets: &dyn SecretStore,
    addon_id: &str,
    url: &mut String,
    headers: &mut Vec<(String, String)>,
) -> Result<Option<String>, RuntimeError> {
    let Some(secret) = &channel.secret else { return Ok(None) };
    let value = secrets
        .get(addon_id, &secret.slot)
        .ok_or_else(|| RuntimeError::new(503, "secret_missing", "a required secret has not been configured"))?;
    if value.chars().any(|c| c.is_control()) {
        return Err(RuntimeError::new(503, "secret_missing", "a required secret has not been configured"));
    }
    match &secret.placement {
        SecretPlacement::Header(name) => headers.push((name.clone(), value.clone())),
        SecretPlacement::Bearer => headers.push(("Authorization".into(), format!("Bearer {value}"))),
        SecretPlacement::Basic => {
            let encoded = base64::engine::general_purpose::STANDARD.encode(value.as_bytes());
            headers.push(("Authorization".into(), format!("Basic {encoded}")));
        }
        SecretPlacement::Query(name) => {
            url.push(if url.contains('?') { '&' } else { '?' });
            url.push_str(name);
            url.push('=');
            url.push_str(&urlencoding::encode(&value));
        }
    }
    Ok(Some(value))
}

/// Replace every occurrence of the secret in the upstream body, so an upstream
/// that echoes a credential cannot hand it to the widget.
fn scrub(body: Vec<u8>, secret: Option<&str>) -> Vec<u8> {
    let Some(secret) = secret.filter(|s| s.len() >= 4) else { return body };
    let needle = secret.as_bytes();
    let mut out = Vec::with_capacity(body.len());
    let mut i = 0;
    while i < body.len() {
        if body[i..].starts_with(needle) {
            out.extend_from_slice(b"[redacted]");
            i += needle.len();
        } else {
            out.push(body[i]);
            i += 1;
        }
    }
    out
}

impl Gateway {
    pub fn new(
        loader: Arc<AddonLoader>,
        fetcher: Fetcher,
        secrets: Arc<dyn SecretStore>,
        config: GatewayConfig,
    ) -> Gateway {
        let cache = TtlCache::new(config.cache_max_entries, config.cache_max_bytes);
        Gateway {
            loader,
            fetcher,
            secrets,
            provider_host: None,
            bus: Arc::new(ChannelBus::default()),
            config,
            requests: RateLimiter::default(),
            intervals: MinInterval::default(),
            cache,
        }
    }

    /// Attach the sandboxed WASM provider host (Phase 2b, behind `SCREENTRA_CAST_ADDON_PROVIDERS`).
    pub fn with_provider_host(mut self, host: Arc<ProviderHost>) -> Gateway {
        self.provider_host = Some(host);
        self
    }

    pub fn provider_host(&self) -> Option<&Arc<ProviderHost>> {
        self.provider_host.as_ref()
    }

    pub fn bus(&self) -> &ChannelBus {
        &self.bus
    }

    pub fn loader(&self) -> &AddonLoader {
        &self.loader
    }

    pub async fn request(
        &self,
        addon_id: &str,
        channel: &str,
        supplied: &BTreeMap<String, String>,
        now: DateTime<Utc>,
        mono: Instant,
    ) -> Result<ChannelResponse, RuntimeError> {
        self.request_scoped(addon_id, channel, supplied, now, mono, false).await
    }

    /// The unauthenticated path (`/api/addons/{id}/public/{channel}`, and the core's compatibility routes):
    /// only `widget_provide` channels the signed manifest marks `public`, and only for packages signed by a
    /// key the *live* trust store lists as first-party.  Everything else looks like an unknown channel.
    pub async fn request_public(
        &self,
        addon_id: &str,
        channel: &str,
        supplied: &BTreeMap<String, String>,
        now: DateTime<Utc>,
        mono: Instant,
    ) -> Result<ChannelResponse, RuntimeError> {
        self.request_scoped(addon_id, channel, supplied, now, mono, true).await
    }

    async fn request_scoped(
        &self,
        addon_id: &str,
        channel: &str,
        supplied: &BTreeMap<String, String>,
        now: DateTime<Utc>,
        mono: Instant,
        public_only: bool,
    ) -> Result<ChannelResponse, RuntimeError> {
        let addon = self.loader.load_active(addon_id, now)?;
        let decl = addon
            .channels
            .iter()
            .find(|c| c.name() == channel)
            .ok_or_else(|| RuntimeError::new(404, "unknown_channel", "the add-on does not declare this channel"))?;
        if public_only {
            let public = matches!(decl, ChannelDecl::Provider(p) if p.public);
            if !public || addon.signer_tier != crate::addon_pkg::trust::Tier::FirstParty {
                return Err(RuntimeError::new(404, "unknown_channel", "the add-on does not declare this channel"));
            }
        }
        if !addon.grant.capabilities.iter().any(|g| g == decl.required_capability()) {
            return Err(RuntimeError::new(403, "not_granted", "the add-on was not granted this channel's capability"));
        }
        match decl {
            ChannelDecl::Internal(internal) => {
                if !supplied.is_empty() {
                    return Err(RuntimeError::new(400, "bad_params", "this channel takes no parameters"));
                }
                if !self.requests.allow(&addon.id, mono, self.config.per_addon_rpm, Duration::from_secs(60)) {
                    return Err(RuntimeError::new(429, "rate_limited", "too many data requests from this add-on"));
                }
                self.read_published(&addon.id, &internal.provider, &internal.channel, now)
            }
            ChannelDecl::Provider(provider) => self.provider_channel(&addon, provider, supplied, now, mono).await,
            // Raw channels exist for the package's own providers only (bodies are not parsed or shaped for widgets).
            ChannelDecl::Http(http) if http.raw => Err(RuntimeError::new(404, "unknown_channel", "the add-on does not declare this channel")),
            ChannelDecl::Http(http) => self.http_channel(&addon, http, supplied, now, mono).await,
        }
    }

    /// Reader side of a cross-add-on channel.  Every check is made against the *current* state of the
    /// publisher (live trust, enabled, granted `events_publish`, declared channel, reader in `allow`);
    /// the reader's own declaration and grant were checked by the caller.
    fn read_published(&self, reader: &str, publisher_id: &str, channel: &str, now: DateTime<Utc>) -> Result<ChannelResponse, RuntimeError> {
        let unavailable = || RuntimeError::new(503, "publisher_unavailable", "the add-on that publishes this channel is not available");
        let publisher = self.loader.load_active(publisher_id, now).map_err(|_| unavailable())?;
        if !publisher.grant.capabilities.iter().any(|g| g == PUBLISH_CAPABILITY) {
            return Err(unavailable());
        }
        let decl = publisher.publications.iter().find(|p| p.name == channel).ok_or_else(unavailable)?;
        if !decl.allow.iter().any(|a| a == reader) {
            // Same answer as "not published" so a reader cannot probe what a publisher offers others.
            return Err(unavailable());
        }
        match self.bus.read(&publisher.id, &publisher.record.manifest_sha256, channel) {
            Some((payload, at)) => Ok(ChannelResponse { payload, stale: false, at }),
            None => Err(RuntimeError::new(404, "no_value", "nothing has been published to this channel yet")),
        }
    }

    /// Answer a provider's `fetch` / `publish` request.  Providers have no sockets: a fetch goes through the
    /// package's own declared `network_egress` channel (all the usual checks, secrets stay host-side), and a
    /// publish goes through the add-on's declared `events_publish` channels.  Never returns an `Err`; the
    /// answer is a small JSON object the provider can parse.
    async fn provider_host_op(&self, addon: &ActiveAddon, op: &str, request: &Value, now: DateTime<Utc>, mono: Instant) -> Value {
        let fail = |code: &str| serde_json::json!({ "ok": false, "error": code });
        if op == "fetch" && request.get("batch").is_some() {
            // Phase 4: several fetches in one host call, run concurrently (bounded) and answered in order.
            let Some(items) = request.get("batch").and_then(Value::as_array) else { return fail("bad_request") };
            if items.is_empty() || items.len() > MAX_FETCH_BATCH {
                return fail("bad_request");
            }
            use futures_util::StreamExt;
            type BoxFut<'f> = std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send + 'f>>;
            let mut futs: Vec<BoxFut<'_>> = Vec::with_capacity(items.len());
            for item in items {
                futs.push(Box::pin(self.provider_fetch_one(addon, item, now, mono)));
            }
            let results: Vec<Value> = futures_util::stream::iter(futs).buffered(BATCH_CONCURRENCY).collect().await;
            return serde_json::json!({ "ok": true, "results": results });
        }
        let Some(name) = request.get("channel").and_then(Value::as_str) else { return fail("bad_request") };
        match op {
            "fetch" => self.provider_fetch_one(addon, request, now, mono).await,
            "publish" => {
                let Some(value) = request.get("value") else { return fail("bad_request") };
                if !addon.grant.capabilities.iter().any(|g| g == PUBLISH_CAPABILITY) {
                    return fail("not_granted");
                }
                let Some(decl) = addon.publications.iter().find(|p| p.name == name) else { return fail("unknown_channel") };
                match self.bus.publish(
                    &addon.id,
                    &addon.record.manifest_sha256,
                    name,
                    value.clone(),
                    decl.max_bytes,
                    Duration::from_secs(decl.min_interval_s),
                    now.to_rfc3339(),
                    mono,
                ) {
                    Ok(()) => serde_json::json!({ "ok": true }),
                    Err(e) => fail(e.code),
                }
            }
            _ => fail("bad_request"),
        }
    }

    /// Test hook: run a provider host op for an installed, active add-on without a WASM helper.
    #[cfg(test)]
    pub(crate) async fn provider_host_op_for_test(&self, addon_id: &str, op: &str, request: &Value, now: DateTime<Utc>, mono: Instant) -> Value {
        let addon = self.loader.load_active(addon_id, now).expect("active add-on");
        self.provider_host_op(&addon, op, request, now, mono).await
    }

    /// One provider `fetch` (also the items of a batch; a batch item cannot itself be a batch).
    async fn provider_fetch_one(&self, addon: &ActiveAddon, request: &Value, now: DateTime<Utc>, mono: Instant) -> Value {
        let fail = |code: &str| serde_json::json!({ "ok": false, "error": code });
        if !request.is_object() || request.get("batch").is_some() {
            return fail("bad_request");
        }
        let Some(name) = request.get("channel").and_then(Value::as_str) else { return fail("bad_request") };
        let mut supplied = BTreeMap::new();
        if let Some(params) = request.get("params") {
            let Some(map) = params.as_object() else { return fail("bad_request") };
            for (k, v) in map {
                let Some(s) = v.as_str() else { return fail("bad_request") };
                supplied.insert(k.clone(), s.to_string());
            }
        }
        let Some(ChannelDecl::Http(http)) = addon.channels.iter().find(|c| c.name() == name) else {
            return fail("unknown_channel");
        };
        if !addon.grant.capabilities.iter().any(|g| g == "network_egress") {
            return fail("not_granted");
        }
        match self.http_channel_counted(addon, http, &supplied, now, mono, false).await {
            Ok(r) => serde_json::json!({ "ok": true, "status": 200, "payload": r.payload, "stale": r.stale, "at": r.at }),
            Err(e) => fail(e.code),
        }
    }

    async fn provider_channel(
        &self,
        addon: &ActiveAddon,
        channel: &ProviderChannel,
        supplied: &BTreeMap<String, String>,
        now: DateTime<Utc>,
        mono: Instant,
    ) -> Result<ChannelResponse, RuntimeError> {
        let host = self
            .provider_host
            .as_ref()
            .ok_or_else(|| RuntimeError::new(501, "providers_disabled", "WASM providers are not enabled on this server"))?;
        // Running package-supplied code needs an explicit administrator approval on top of the capability grant
        // (off by default, bound to this grant, audited when given or taken back).
        if !addon.grant.has_approval(APPROVAL_PROVIDERS) {
            return Err(RuntimeError::new(403, "providers_not_approved", "an administrator has not approved this add-on's providers"));
        }
        let values = channel.check_params(supplied).map_err(|m| RuntimeError::new(400, "bad_params", m))?;
        if !self.requests.allow(&addon.id, mono, self.config.per_addon_rpm, Duration::from_secs(60)) {
            return Err(RuntimeError::new(429, "rate_limited", "too many data requests from this add-on"));
        }
        let cache_key = format!(
            "P|{}|{}|{}|{}",
            addon.id,
            addon.record.manifest_sha256,
            channel.name,
            values.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")
        );
        let cached = self.cache.get(&cache_key, mono);
        if let Some((hit, age)) = &cached {
            if *age < Duration::from_secs(channel.cache_s) {
                return Ok(ChannelResponse { payload: hit.payload.clone(), stale: false, at: hit.at.clone() });
            }
        }
        let stale_response = |reason: RuntimeError| -> Result<ChannelResponse, RuntimeError> {
            match &cached {
                Some((hit, age)) if *age <= self.config.stale_max_age => {
                    Ok(ChannelResponse { payload: hit.payload.clone(), stale: true, at: hit.at.clone() })
                }
                _ => Err(reason),
            }
        };
        let interval_key = format!("P|{}|{}", addon.id, channel.name);
        if !self.intervals.allow(&interval_key, mono, Duration::from_secs(channel.min_interval_s)) {
            return stale_response(RuntimeError::new(429, "rate_limited", "this channel was called too recently"));
        }
        // The module is a file listed (and digest-verified) by the signed manifest.
        let component = addon
            .manifest
            .components
            .iter()
            .find(|c| c.kind == "provider" && c.id == channel.component)
            .ok_or_else(|| RuntimeError::new(500, "integrity", "the provider component is missing"))?;
        let entry = component.entry.as_deref().ok_or_else(|| RuntimeError::new(500, "integrity", "the provider has no module"))?;
        let module = addon.read_asset(addon.url_digest(), entry)?;
        let mut key = ProviderKey::new(&addon.id, &addon.record.manifest_sha256, &component.id);
        if let Some(l) = component.limits.as_ref() {
            key.fuel = l.fuel;
            key.memory_mb = l.memory_mb;
            key.fetches = l.fetches;
            key.timeout_s = l.timeout_s;
            key.output_bytes = l.output_kb.map(|k| k as usize * 1024);
        }
        let output_cap = key.output_bytes.unwrap_or(MAX_PAYLOAD_BYTES);
        let request = serde_json::json!({ "channel": channel.name, "params": values });
        let out = host
            .call(&key, &module.bytes, request, |op, req| async move { self.provider_host_op(addon, &op, &req, now, mono).await })
            .await;
        let out = match out {
            Ok(o) => {
                // Phase 4: resource use per call (debug), and a warning when a call nears its fuel budget.
                log::debug!("addon {} channel {}: provider fuel_used={} memory_kib={}", addon.id, channel.name, o.fuel_used, o.memory_bytes / 1024);
                if key.fuel.is_some_and(|f| o.fuel_used > f / 4 * 3) {
                    log::warn!("addon {} channel {}: provider used {} of its {} fuel", addon.id, channel.name, o.fuel_used, key.fuel.unwrap_or(0));
                }
                o
            }
            Err(failure) => {
                log::warn!("addon {} channel {}: provider failed: {}", addon.id, channel.name, failure.code);
                return stale_response(failure.to_runtime());
            }
        };
        // A *soft error* (`{"$error": "<code>"}`, ABI v1): the provider ran fine but has nothing fresh to say
        // (its upstream is down, the location is not covered, …).  Not cached, not counted against the
        // provider's breaker; the stale cache answers if it can.
        if let Some(code) = soft_error_code(&out.response) {
            log::info!("addon {} channel {}: provider soft error: {code}", addon.id, channel.name);
            return stale_response(RuntimeError::new(502, "provider_unavailable", format!("the provider has no data ({code})")));
        }
        let size = serde_json::to_vec(&out.response).map(|v| v.len()).unwrap_or(usize::MAX);
        if size > output_cap {
            return stale_response(RuntimeError::new(502, "too_large", "payload exceeds the provider's output cap"));
        }
        let at = now.to_rfc3339();
        self.cache.put(&cache_key, Cached { payload: out.response.clone(), at: at.clone() }, size, mono, self.config.stale_max_age);
        Ok(ChannelResponse { payload: out.response, stale: false, at })
    }

    async fn http_channel(
        &self,
        addon: &ActiveAddon,
        channel: &HttpChannel,
        supplied: &BTreeMap<String, String>,
        now: DateTime<Utc>,
        mono: Instant,
    ) -> Result<ChannelResponse, RuntimeError> {
        self.http_channel_counted(addon, channel, supplied, now, mono, true).await
    }

    /// `count_request` is false for a provider's own `fetch`: the request that started the provider call
    /// was already counted, and a call can fetch at most `max_fetches` times (plus the channel's own
    /// minimum interval and cache apply as usual).
    async fn http_channel_counted(
        &self,
        addon: &ActiveAddon,
        channel: &HttpChannel,
        supplied: &BTreeMap<String, String>,
        now: DateTime<Utc>,
        mono: Instant,
        count_request: bool,
    ) -> Result<ChannelResponse, RuntimeError> {
        let values = channel.check_params(supplied).map_err(|m| RuntimeError::new(400, "bad_params", m))?;
        if count_request && !self.requests.allow(&addon.id, mono, self.config.per_addon_rpm, Duration::from_secs(60)) {
            return Err(RuntimeError::new(429, "rate_limited", "too many data requests from this add-on"));
        }
        let cache_key = format!(
            "{}|{}|{}|{}",
            addon.id,
            addon.record.manifest_sha256,
            channel.name,
            values.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")
        );
        let cached = self.cache.get(&cache_key, mono);
        if let Some((hit, age)) = &cached {
            if *age < Duration::from_secs(channel.cache_s) {
                return Ok(ChannelResponse { payload: hit.payload.clone(), stale: false, at: hit.at.clone() });
            }
        }
        let stale_response = |reason: RuntimeError| -> Result<ChannelResponse, RuntimeError> {
            match &cached {
                Some((hit, age)) if *age <= self.config.stale_max_age => {
                    Ok(ChannelResponse { payload: hit.payload.clone(), stale: true, at: hit.at.clone() })
                }
                _ => Err(reason),
            }
        };
        let interval_key = format!("{}|{}", addon.id, channel.name);
        if !self.intervals.allow(&interval_key, mono, Duration::from_secs(channel.min_interval_s)) {
            return stale_response(RuntimeError::new(429, "rate_limited", "this channel was fetched too recently"));
        }
        let url = channel.render_url(&values).map_err(|m| RuntimeError::new(400, "bad_params", m))?;
        let mut url = url;
        let mut headers = vec![("Accept".to_string(), channel.content_types.join(", "))];
        let secret = apply_secret(channel, self.secrets.as_ref(), &addon.id, &mut url, &mut headers)?;
        let plan = FetchPlan {
            url,
            host: channel.host.clone(),
            port: channel.port,
            headers,
            max_bytes: channel.max_bytes,
            content_types: channel.content_types.clone(),
            redirects: channel.redirects,
            timeout: self.config.fetch_timeout,
            post_json: channel.body.clone(),
        };
        let fetched = match self.fetcher.fetch(&plan).await {
            Ok(f) => f,
            Err(error) => {
                log::warn!("addon {} channel {}: upstream failed: {}", addon.id, channel.name, error.code());
                return stale_response(upstream_error(&error));
            }
        };
        let body = scrub(fetched.body, secret.as_deref());
        let payload = if channel.raw {
            serde_json::json!({
                "content_type": fetched.content_type,
                "base64": base64::engine::general_purpose::STANDARD.encode(&body),
            })
        } else if is_json_type(&fetched.content_type) {
            serde_json::from_slice::<Value>(&body)
                .map_err(|_| RuntimeError::new(502, "bad_payload", "upstream JSON could not be parsed"))?
        } else {
            let text = String::from_utf8(body).map_err(|_| RuntimeError::new(502, "bad_payload", "upstream text is not UTF-8"))?;
            serde_json::json!({ "content_type": fetched.content_type, "text": text })
        };
        let size = serde_json::to_vec(&payload).map(|v| v.len()).unwrap_or(usize::MAX);
        // Widget-facing answers keep the widget payload cap; a provider's own fetch is bounded by the channel's
        // declared max_bytes (already enforced on the body) and the helper's answer cap.
        if count_request && size > MAX_PAYLOAD_BYTES {
            return stale_response(RuntimeError::new(502, "too_large", "payload exceeds the widget payload cap"));
        }
        let at = now.to_rfc3339();
        self.cache.put(&cache_key, Cached { payload: payload.clone(), at: at.clone() }, size, mono, self.config.stale_max_age);
        Ok(ChannelResponse { payload, stale: false, at })
    }
}

/// `application/json` and structured-syntax `+json` types (`application/geo+json`, which NWS serves, …)
/// are handed to widgets and providers parsed.
pub fn is_json_type(content_type: &str) -> bool {
    content_type == "application/json"
        || content_type.strip_prefix("application/").is_some_and(|sub| sub.ends_with("+json") && sub.len() > 5)
}

/// `{"$error": "<code>"}` (and nothing else) from a provider = soft error; the code is sanitised.
pub fn soft_error_code(response: &Value) -> Option<String> {
    let map = response.as_object()?;
    if map.len() != 1 {
        return None;
    }
    let code = map.get("$error")?.as_str()?;
    let clean: String = code.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(48).collect();
    Some(if clean.is_empty() { "unknown".to_string() } else { clean })
}
