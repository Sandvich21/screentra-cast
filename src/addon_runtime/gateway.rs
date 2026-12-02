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
use super::limits::{MinInterval, RateLimiter, TtlCache};
use super::net::{FetchError, FetchPlan, Fetcher};
use super::secrets::SecretStore;
use super::RuntimeError;
use crate::addon_pkg::channels::{ChannelDecl, HttpChannel, SecretPlacement};
use base64::Engine;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A payload delivered to a widget is at most this large (design 6.4: 256 KiB).
pub const MAX_PAYLOAD_BYTES: usize = 256 * 1024;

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
            cache_max_entries: 256,
            cache_max_bytes: 8 * 1024 * 1024,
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

/// Cross-add-on channel providers (calendar).  Phase 2a ships no provider.
pub trait ProviderRegistry: Send + Sync {
    fn serve(&self, provider: &str, channel: &str) -> Option<Value>;
}

pub struct NoProviders;

impl ProviderRegistry for NoProviders {
    fn serve(&self, _provider: &str, _channel: &str) -> Option<Value> {
        None
    }
}

pub struct Gateway {
    loader: Arc<AddonLoader>,
    fetcher: Fetcher,
    secrets: Arc<dyn SecretStore>,
    providers: Arc<dyn ProviderRegistry>,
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
        providers: Arc<dyn ProviderRegistry>,
        config: GatewayConfig,
    ) -> Gateway {
        let cache = TtlCache::new(config.cache_max_entries, config.cache_max_bytes);
        Gateway { loader, fetcher, secrets, providers, config, requests: RateLimiter::default(), intervals: MinInterval::default(), cache }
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
        let addon = self.loader.load_active(addon_id, now)?;
        let decl = addon
            .channels
            .iter()
            .find(|c| c.name() == channel)
            .ok_or_else(|| RuntimeError::new(404, "unknown_channel", "the add-on does not declare this channel"))?;
        if !addon.grant.capabilities.iter().any(|g| g == decl.required_capability()) {
            return Err(RuntimeError::new(403, "not_granted", "the add-on was not granted this channel's capability"));
        }
        match decl {
            ChannelDecl::Internal(internal) => {
                if !supplied.is_empty() {
                    return Err(RuntimeError::new(400, "bad_params", "this channel takes no parameters"));
                }
                match self.providers.serve(&internal.provider, &internal.channel) {
                    Some(payload) => Ok(ChannelResponse { payload, stale: false, at: now.to_rfc3339() }),
                    None => Err(RuntimeError::new(501, "provider_unavailable", "no provider serves this channel yet")),
                }
            }
            ChannelDecl::Http(http) => self.http_channel(&addon, http, supplied, now, mono).await,
        }
    }

    async fn http_channel(
        &self,
        addon: &ActiveAddon,
        channel: &HttpChannel,
        supplied: &BTreeMap<String, String>,
        now: DateTime<Utc>,
        mono: Instant,
    ) -> Result<ChannelResponse, RuntimeError> {
        let values = channel.check_params(supplied).map_err(|m| RuntimeError::new(400, "bad_params", m))?;
        if !self.requests.allow(&addon.id, mono, self.config.per_addon_rpm, Duration::from_secs(60)) {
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
        };
        let fetched = match self.fetcher.fetch(&plan).await {
            Ok(f) => f,
            Err(error) => {
                log::warn!("addon {} channel {}: upstream failed: {}", addon.id, channel.name, error.code());
                return stale_response(upstream_error(&error));
            }
        };
        let body = scrub(fetched.body, secret.as_deref());
        let payload = if fetched.content_type == "application/json" {
            serde_json::from_slice::<Value>(&body)
                .map_err(|_| RuntimeError::new(502, "bad_payload", "upstream JSON could not be parsed"))?
        } else {
            let text = String::from_utf8(body).map_err(|_| RuntimeError::new(502, "bad_payload", "upstream text is not UTF-8"))?;
            serde_json::json!({ "content_type": fetched.content_type, "text": text })
        };
        let size = serde_json::to_vec(&payload).map(|v| v.len()).unwrap_or(usize::MAX);
        if size > MAX_PAYLOAD_BYTES {
            return stale_response(RuntimeError::new(502, "too_large", "payload exceeds the widget payload cap"));
        }
        let at = now.to_rfc3339();
        self.cache.put(&cache_key, Cached { payload: payload.clone(), at: at.clone() }, size, mono, self.config.stale_max_age);
        Ok(ChannelResponse { payload, stale: false, at })
    }
}
