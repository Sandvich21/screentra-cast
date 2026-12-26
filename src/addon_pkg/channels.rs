//! Data channels a widget may ask the host for.
//!
//! A widget cannot make network requests.  It can only ask the host for a
//! **named channel** that its signed manifest declares, under one of two
//! capabilities:
//!
//! * `network_egress` — `"channels": [{ "name", "url", "params", "secret", ... }]`:
//!   the host performs one HTTPS GET to a URL built from a template whose scheme,
//!   host and port are literal (placeholders may only appear in the path and
//!   query), so the destination host is fixed by the signed manifest.
//! * `host_api_read` — `"channels": [{ "name", "provider", "channel" }]`: a
//!   cross-add-on channel published by another add-on (calendar).  The publisher
//!   must declare it under `events_publish` and name the reader in `allow`.
//! * `widget_provide` (Phase 2b) — `"channels": [{ "name", "component", "params", ... }]`: the
//!   channel is answered by one of the package's own WASM `provider` components, run in the
//!   sandboxed add-on host helper.  The provider can only reach the network through the
//!   package's own `network_egress` channels.
//! * `events_publish` (Phase 2b) — `"channels": [{ "name", "max_bytes", "min_interval_s", "allow" }]`:
//!   channels the add-on may publish to (from a provider); `allow` lists the add-on ids that may read them.
//!
//! This module is pure (std + serde_json) so manifest validation and the
//! `screentra-addon validate` command apply exactly the rules the host enforces.

use super::manifest::{validate_id, Capability, PackageManifest, PlayerCachePolicy};
use super::{PkgError, PkgResult};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_CHANNELS: usize = 16;
/// `network_egress` channels are counted separately (Phase 4: the traffic add-on reaches ~60 fixed feeds).
pub const MAX_EGRESS_CHANNELS: usize = 96;
/// `deliver: "raw"` channels (provider-only) may carry larger bodies than widget-facing ones.
pub const MAX_RAW_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Fixed JSON request bodies of `POST` channels.
pub const MAX_POST_BODY_BYTES: usize = 4096;
pub const MAX_PARAMS: usize = 8;
pub const MAX_URL_TEMPLATE_BYTES: usize = 1024;
/// Longest string parameter value (Phase 4: 512, was 256; CTroads takes a ~300-byte JSON list query).
pub const MAX_STRING_PARAM_LEN: usize = 512;
pub const DEFAULT_CACHE_S: u64 = 30;
pub const MAX_CACHE_S: u64 = 3600;
pub const DEFAULT_MIN_INTERVAL_S: u64 = 1;
pub const DEFAULT_MAX_BYTES: usize = 256 * 1024;
pub const MAX_MAX_BYTES: usize = 1024 * 1024;
pub const ALLOWED_PORTS: [u16; 2] = [443, 8443];
pub const DEFAULT_CONTENT_TYPES: &[&str] = &[
    "application/json",
    "text/plain",
    "text/csv",
    "application/xml",
    "text/xml",
    "text/calendar",
];
/// Capability kinds that may declare channels, and what each kind's channels are.
pub const HTTP_CHANNEL_CAPABILITY: &str = "network_egress";
pub const INTERNAL_CHANNEL_CAPABILITY: &str = "host_api_read";
pub const PROVIDER_CHANNEL_CAPABILITY: &str = "widget_provide";
pub const PUBLISH_CAPABILITY: &str = "events_publish";
pub const DEFAULT_PUBLISH_BYTES: usize = 64 * 1024;
pub const MAX_PUBLISH_BYTES: usize = 256 * 1024;
pub const MAX_PUBLISH_ALLOW: usize = 16;

const FORBIDDEN_HEADERS: &[&str] = &[
    "host", "content-length", "content-type", "transfer-encoding", "connection", "cookie", "set-cookie",
    "upgrade", "te", "trailer", "expect", "proxy-authorization", "proxy-connection", "forwarded",
    "x-forwarded-for", "x-forwarded-host", "x-forwarded-proto", "x-real-ip", "user-agent", "accept-encoding",
];
const FORBIDDEN_SUFFIXES: &[&str] = &[
    ".localhost", ".local", ".internal", ".lan", ".home", ".arpa", ".intranet", ".corp", ".private",
    ".invalid", ".test", ".localdomain", ".onion",
];

fn bad(message: impl Into<String>) -> PkgError {
    PkgError::new("invalid_manifest", message)
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParamKind {
    String { max_len: usize },
    Integer { min: Option<i64>, max: Option<i64> },
    Number { min: Option<f64>, max: Option<f64> },
    Enum(Vec<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParamSpec {
    pub kind: ParamKind,
    pub required: bool,
    pub default: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretPlacement {
    Header(String),
    Query(String),
    Bearer,
    Basic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretUse {
    pub slot: String,
    pub placement: SecretPlacement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redirects {
    None,
    SameHost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    /// Phase 4: a POST with a fixed JSON body from the signed manifest (no parameters in the body).
    Post,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HttpChannel {
    pub name: String,
    pub url_template: String,
    pub host: String,
    pub port: u16,
    pub params: BTreeMap<String, ParamSpec>,
    pub secret: Option<SecretUse>,
    pub cache_s: u64,
    pub min_interval_s: u64,
    pub max_bytes: usize,
    pub content_types: Vec<String>,
    pub redirects: Redirects,
    pub method: HttpMethod,
    /// Serialized fixed JSON body (POST only).
    pub body: Option<String>,
    /// Phase 4: `deliver: "raw"` — the body is handed to the package's own providers as base64 bytes (never
    /// parsed by the host, any content type when `content_types` is `["*/*"]`); widgets cannot read it.
    pub raw: bool,
    /// Declared player cache policy, if the channel set one.  `None` means inherit.
    pub player_cache: Option<PlayerCachePolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InternalChannel {
    pub name: String,
    pub provider: String,
    pub channel: String,
    /// Declared player cache policy, if the channel set one.  `None` means inherit.
    pub player_cache: Option<PlayerCachePolicy>,
}

/// A channel answered by one of the package's own WASM provider components.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderChannel {
    pub name: String,
    /// Id of a `provider` component in the same manifest.
    pub component: String,
    pub params: BTreeMap<String, ParamSpec>,
    pub cache_s: u64,
    pub min_interval_s: u64,
    /// Run the provider on this period without anyone asking (30 s–24 h), so a publisher keeps its published
    /// channels fresh.  Only for channels that need no parameters.
    pub schedule_s: Option<u64>,
    /// Readable without a session through `/api/addons/{id}/public/{channel}` (Phase 3: what the core's
    /// open `/api/weather/*` routes were).  Honoured only for add-ons signed by a first-party key; validated
    /// here, enforced by the gateway at request time.
    pub public: bool,
    /// Declared player cache policy, if the channel set one.  `None` means inherit.
    pub player_cache: Option<PlayerCachePolicy>,
}

/// A channel the add-on may publish to; `allow` names the add-ons that may read it.
#[derive(Debug, Clone, PartialEq)]
pub struct PublishDecl {
    pub name: String,
    pub max_bytes: usize,
    pub min_interval_s: u64,
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChannelDecl {
    Http(HttpChannel),
    Internal(InternalChannel),
    Provider(ProviderChannel),
}

impl ChannelDecl {
    pub fn name(&self) -> &str {
        match self {
            ChannelDecl::Http(c) => &c.name,
            ChannelDecl::Internal(c) => &c.name,
            ChannelDecl::Provider(c) => &c.name,
        }
    }

    /// Capability kind that must be granted to use this channel.
    pub fn required_capability(&self) -> &'static str {
        match self {
            ChannelDecl::Http(_) => HTTP_CHANNEL_CAPABILITY,
            ChannelDecl::Internal(_) => INTERNAL_CHANNEL_CAPABILITY,
            ChannelDecl::Provider(_) => PROVIDER_CHANNEL_CAPABILITY,
        }
    }

    /// Channel-level `player_cache` as declared, if any.
    pub fn declared_player_cache(&self) -> Option<PlayerCachePolicy> {
        match self {
            ChannelDecl::Http(c) => c.player_cache,
            ChannelDecl::Internal(c) => c.player_cache,
            ChannelDecl::Provider(c) => c.player_cache,
        }
    }

    /// HTTP and provider channels always carry a `cache_s` TTL after parse.
    pub fn has_cache_s(&self) -> bool {
        matches!(self, ChannelDecl::Http(_) | ChannelDecl::Provider(_))
    }
}

/// True for camera / live-media add-ons: `camera_capture`, or a service-tier
/// widget with no data channels (the bundled camera package).
pub fn addon_is_live_media(manifest: &PackageManifest, channels: &[ChannelDecl]) -> bool {
    if manifest.capabilities.iter().any(|c| c.kind == "camera_capture") {
        return true;
    }
    let has_service = manifest.components.iter().any(|c| c.kind == "service");
    let has_widget = manifest.components.iter().any(|c| c.kind == "widget");
    has_service && has_widget && channels.is_empty()
}

/// Resolve the player cache policy for one channel.
/// Precedence: channel override, then add-on override, then inferred defaults.
pub fn resolve_player_cache(
    addon: Option<PlayerCachePolicy>,
    channel: Option<PlayerCachePolicy>,
    live_media: bool,
    has_cache_s: bool,
) -> PlayerCachePolicy {
    if let Some(policy) = channel {
        return policy;
    }
    if let Some(policy) = addon {
        return policy;
    }
    if live_media {
        return PlayerCachePolicy::LiveOnly;
    }
    if has_cache_s {
        PlayerCachePolicy::Cacheable
    } else {
        PlayerCachePolicy::LiveOnly
    }
}

/// Add-on-level policy advertised on descriptors when the manifest omits it.
pub fn resolve_addon_player_cache(manifest: &PackageManifest, channels: &[ChannelDecl]) -> PlayerCachePolicy {
    if let Some(policy) = manifest.player_cache {
        return policy;
    }
    if addon_is_live_media(manifest, channels) {
        return PlayerCachePolicy::LiveOnly;
    }
    if channels.iter().any(ChannelDecl::has_cache_s) {
        PlayerCachePolicy::Cacheable
    } else {
        PlayerCachePolicy::LiveOnly
    }
}

fn parse_player_cache(raw: Option<&str>) -> Result<Option<PlayerCachePolicy>, String> {
    match raw {
        None => Ok(None),
        Some("cacheable") => Ok(Some(PlayerCachePolicy::Cacheable)),
        Some("live-only") => Ok(Some(PlayerCachePolicy::LiveOnly)),
        Some(_) => Err("player_cache must be 'cacheable' or 'live-only'".into()),
    }
}

// ---- raw (serde) forms ------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawParam {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    values: Vec<String>,
    #[serde(default)]
    max_len: Option<usize>,
    #[serde(default)]
    min: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
    #[serde(default = "yes")]
    required: bool,
    #[serde(default)]
    default: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSecret {
    slot: String,
    #[serde(rename = "as")]
    placement: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChannel {
    name: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    params: BTreeMap<String, RawParam>,
    #[serde(default)]
    secret: Option<RawSecret>,
    #[serde(default)]
    cache_s: Option<u64>,
    #[serde(default)]
    min_interval_s: Option<u64>,
    #[serde(default)]
    max_bytes: Option<usize>,
    #[serde(default)]
    content_types: Option<Vec<String>>,
    #[serde(default)]
    redirects: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    component: Option<String>,
    #[serde(default)]
    schedule_s: Option<u64>,
    #[serde(default)]
    public: Option<bool>,
    #[serde(default)]
    body: Option<serde_json::Value>,
    #[serde(default)]
    deliver: Option<String>,
    #[serde(default)]
    player_cache: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPublish {
    name: String,
    #[serde(default)]
    max_bytes: Option<usize>,
    #[serde(default)]
    min_interval_s: Option<u64>,
    #[serde(default)]
    allow: Vec<String>,
}

// ---- validation helpers -----------------------------------------------------

pub fn is_ident(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn is_channel_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn is_safe_token(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_host(host: &str) -> Result<(), String> {
    if host.is_empty() || host.len() > 253 {
        return Err("host length".into());
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return Err("host must be a fully qualified DNS name".into());
    }
    for label in &labels {
        let b = label.as_bytes();
        let ok = !b.is_empty()
            && b.len() <= 63
            && b[0].is_ascii_alphanumeric()
            && b[b.len() - 1].is_ascii_alphanumeric()
            && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-');
        if !ok {
            return Err("host must be lowercase letters, digits, '-' and '.'".into());
        }
    }
    // IP literals in any spelling (1.2.3.4, 127.1, 0x7f.0.0.1, 2130706433) end in a numeric or hex-looking label.
    let last = labels[labels.len() - 1];
    if last.bytes().all(|c| c.is_ascii_digit()) || last.starts_with("0x") {
        return Err("IP address hosts are not allowed".into());
    }
    let dotted = format!(".{host}");
    if FORBIDDEN_SUFFIXES.iter().any(|s| dotted.ends_with(s)) {
        return Err("host is in a local or reserved namespace".into());
    }
    Ok(())
}

/// Split a validated template into `(host, port, path_and_query)`.
fn split_template(template: &str) -> Result<(String, u16, String), String> {
    if template.len() > MAX_URL_TEMPLATE_BYTES {
        return Err("url template is too long".into());
    }
    let rest = template
        .strip_prefix("https://")
        .ok_or_else(|| "only https:// URLs are allowed".to_string())?;
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => {
            let port: u16 = p.parse().map_err(|_| "invalid port".to_string())?;
            if p.len() > 5 || !ALLOWED_PORTS.contains(&port) {
                return Err("port must be 443 or 8443".into());
            }
            (h, port)
        }
        None => (authority, 443),
    };
    valid_host(host)?;
    if !tail.is_empty() && !tail.starts_with('/') && !tail.starts_with('?') {
        return Err("malformed url".into());
    }
    // Path and query: a strict charset, no '%' (nothing can smuggle an encoded
    // separator or dot segment), no '#', no whitespace/backslash/control.
    for b in tail.bytes() {
        let ok = b.is_ascii_alphanumeric()
            || b"._~!$&'()*+,;=:@/?{}-".contains(&b);
        if !ok {
            return Err("url path/query contains a character that is not allowed".into());
        }
    }
    let path = tail.split('?').next().unwrap_or("");
    if path.split('/').any(|s| s == ".." || s == ".") {
        return Err("dot segments are not allowed".into());
    }
    Ok((host.to_string(), port, tail.to_string()))
}

/// Names of `{placeholders}` in order, validating brace structure.
fn placeholders(tail: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let bytes = tail.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                let close = tail[i..].find('}').ok_or_else(|| "unclosed '{'".to_string())? + i;
                let name = &tail[i + 1..close];
                if !is_ident(name, 32) {
                    return Err("placeholder names are lowercase letters, digits and '_'".into());
                }
                out.push(name.to_string());
                i = close + 1;
            }
            b'}' => return Err("unmatched '}'".into()),
            _ => i += 1,
        }
    }
    Ok(out)
}

fn parse_param(name: &str, raw: RawParam) -> Result<ParamSpec, String> {
    if !is_ident(name, 32) {
        return Err(format!("parameter name '{name}' is invalid"));
    }
    let safe_value = |v: &str| {
        !v.is_empty()
            && v.len() <= 64
            && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-:+,".contains(&b))
            && v != "."
            && v != ".."
    };
    let kind = match raw.kind.as_str() {
        "string" => ParamKind::String { max_len: raw.max_len.unwrap_or(128).clamp(1, MAX_STRING_PARAM_LEN) },
        "integer" => {
            let to_i = |v: Option<f64>| v.filter(|f| f.is_finite() && f.abs() < 9e15).map(|f| f as i64);
            ParamKind::Integer { min: to_i(raw.min), max: to_i(raw.max) }
        }
        "number" => ParamKind::Number {
            min: raw.min.filter(|f| f.is_finite()),
            max: raw.max.filter(|f| f.is_finite()),
        },
        "enum" => {
            if raw.values.is_empty() || raw.values.len() > 64 || !raw.values.iter().all(|v| safe_value(v)) {
                return Err(format!("enum parameter '{name}' needs 1-64 safe values"));
            }
            ParamKind::Enum(raw.values)
        }
        _ => return Err(format!("parameter '{name}' has an unknown type")),
    };
    let spec = ParamSpec { kind, required: raw.required, default: raw.default };
    if let Some(default) = &spec.default {
        spec.validate_value(default).map_err(|e| format!("default of '{name}': {e}"))?;
    }
    Ok(spec)
}

impl ParamSpec {
    /// Validate and canonicalise a value a widget supplied.  The result is safe to
    /// percent-encode into a path or query component.
    pub fn validate_value(&self, raw: &str) -> Result<String, &'static str> {
        if raw.is_empty() || raw.chars().any(|c| c.is_control()) {
            return Err("empty or control characters");
        }
        match &self.kind {
            ParamKind::String { max_len } => {
                if raw.chars().count() > *max_len {
                    return Err("too long");
                }
                if raw == "." || raw == ".." {
                    return Err("dot segment");
                }
                Ok(raw.to_string())
            }
            ParamKind::Integer { min, max } => {
                let digits = raw.strip_prefix('-').unwrap_or(raw);
                if digits.is_empty() || digits.len() > 15 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err("not an integer");
                }
                let v: i64 = raw.parse().map_err(|_| "not an integer")?;
                if min.is_some_and(|m| v < m) || max.is_some_and(|m| v > m) {
                    return Err("out of range");
                }
                Ok(v.to_string())
            }
            ParamKind::Number { min, max } => {
                let body = raw.strip_prefix('-').unwrap_or(raw);
                let mut parts = body.splitn(2, '.');
                let int = parts.next().unwrap_or("");
                let frac = parts.next();
                let ok = !int.is_empty()
                    && int.len() <= 12
                    && int.bytes().all(|b| b.is_ascii_digit())
                    && frac.map_or(true, |f| !f.is_empty() && f.len() <= 12 && f.bytes().all(|b| b.is_ascii_digit()));
                if !ok {
                    return Err("not a number");
                }
                let v: f64 = raw.parse().map_err(|_| "not a number")?;
                if !v.is_finite() || min.is_some_and(|m| v < m) || max.is_some_and(|m| v > m) {
                    return Err("out of range");
                }
                Ok(raw.to_string())
            }
            ParamKind::Enum(values) => {
                if values.iter().any(|v| v == raw) {
                    Ok(raw.to_string())
                } else {
                    Err("not an allowed value")
                }
            }
        }
    }
}

fn parse_secret(raw: RawSecret, template_tail: &str) -> Result<SecretUse, String> {
    if !is_ident(&raw.slot, 32) {
        return Err("secret slot names are lowercase letters, digits and '_'".into());
    }
    let placement = match raw.placement.as_str() {
        "bearer" => SecretPlacement::Bearer,
        "basic" => SecretPlacement::Basic,
        other => {
            if let Some(name) = other.strip_prefix("header:") {
                if !is_safe_token(name, 64) || name.contains('_') || FORBIDDEN_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
                    return Err("secret header name is not allowed".into());
                }
                SecretPlacement::Header(name.to_string())
            } else if let Some(name) = other.strip_prefix("query:") {
                if !is_safe_token(name, 32) {
                    return Err("secret query name is not allowed".into());
                }
                let probe_a = format!("?{name}=");
                let probe_b = format!("&{name}=");
                if template_tail.contains(&probe_a) || template_tail.contains(&probe_b) {
                    return Err("url template already sets the secret's query parameter".into());
                }
                SecretPlacement::Query(name.to_string())
            } else {
                return Err("secret placement must be header:<Name>, query:<name>, bearer or basic".into());
            }
        }
    };
    Ok(SecretUse { slot: raw.slot, placement })
}

fn parse_http_channel(raw: RawChannel) -> Result<HttpChannel, String> {
    if raw.provider.is_some() || raw.channel.is_some() || raw.component.is_some() || raw.schedule_s.is_some() || raw.public.is_some() {
        return Err("network_egress channels cannot name a provider or a schedule".into());
    }
    let url = raw.url.ok_or_else(|| "channel needs a url".to_string())?;
    let method = match raw.method.as_deref() {
        None | Some("GET") => HttpMethod::Get,
        Some("POST") => HttpMethod::Post,
        Some(_) => return Err("method must be GET or POST".into()),
    };
    let body = match (&method, raw.body) {
        (HttpMethod::Get, None) => None,
        (HttpMethod::Get, Some(_)) => return Err("only POST channels have a body".into()),
        (HttpMethod::Post, None) => return Err("a POST channel needs a fixed JSON body".into()),
        (HttpMethod::Post, Some(v)) => {
            if !(v.is_object() || v.is_array()) {
                return Err("a POST body must be a JSON object or array".into());
            }
            let s = serde_json::to_string(&v).map_err(|e| e.to_string())?;
            if s.len() > MAX_POST_BODY_BYTES {
                return Err("a POST body must be at most 4096 bytes".into());
            }
            Some(s)
        }
    };
    let deliver_raw = match raw.deliver.as_deref() {
        None | Some("parsed") => false,
        Some("raw") => true,
        Some(_) => return Err("deliver must be 'parsed' or 'raw'".into()),
    };
    let (host, port, tail) = split_template(&url)?;
    let used = placeholders(&tail)?;
    if raw.params.len() > MAX_PARAMS {
        return Err("too many channel parameters".into());
    }
    let mut params = BTreeMap::new();
    for (name, spec) in raw.params {
        params.insert(name.clone(), parse_param(&name, spec)?);
    }
    for name in &used {
        if !params.contains_key(name) {
            return Err(format!("placeholder '{name}' is not a declared parameter"));
        }
    }
    for name in params.keys() {
        if !used.contains(name) {
            return Err(format!("parameter '{name}' is never used in the url"));
        }
    }
    let secret = raw.secret.map(|s| parse_secret(s, &tail)).transpose()?;
    let cache_s = raw.cache_s.unwrap_or(DEFAULT_CACHE_S);
    if !(1..=MAX_CACHE_S).contains(&cache_s) {
        return Err("cache_s must be 1-3600".into());
    }
    let min_interval_s = raw.min_interval_s.unwrap_or(DEFAULT_MIN_INTERVAL_S);
    if min_interval_s > 3600 {
        return Err("min_interval_s must be at most 3600".into());
    }
    let max_bytes = raw.max_bytes.unwrap_or(DEFAULT_MAX_BYTES);
    if deliver_raw {
        if !(1024..=MAX_RAW_MAX_BYTES).contains(&max_bytes) {
            return Err("max_bytes must be 1024-4194304 for raw channels".into());
        }
    } else if !(1024..=MAX_MAX_BYTES).contains(&max_bytes) {
        return Err("max_bytes must be 1024-1048576".into());
    }
    let content_types = match raw.content_types {
        Some(list) if deliver_raw && list.len() == 1 && list[0] == "*/*" => list,
        Some(list) => {
            let ok = !list.is_empty()
                && list.len() <= 8
                && list.iter().all(|t| {
                    let Some((a, b)) = t.split_once('/') else { return false };
                    !a.is_empty()
                        && !b.is_empty()
                        && a.bytes().all(|c| c.is_ascii_lowercase())
                        && b.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b".+-".contains(&c))
                });
            if !ok {
                return Err("content_types must be 1-8 exact lowercase media types".into());
            }
            list
        }
        None => DEFAULT_CONTENT_TYPES.iter().map(|s| s.to_string()).collect(),
    };
    let redirects = match raw.redirects.as_deref() {
        None | Some("none") => Redirects::None,
        Some("same_host") => Redirects::SameHost,
        Some(_) => return Err("redirects must be 'none' or 'same_host'".into()),
    };
    if method == HttpMethod::Post && redirects != Redirects::None {
        return Err("POST channels cannot follow redirects".into());
    }
    let player_cache = parse_player_cache(raw.player_cache.as_deref())?;
    Ok(HttpChannel {
        name: raw.name,
        url_template: url,
        host,
        port,
        params,
        secret,
        cache_s,
        min_interval_s,
        max_bytes,
        content_types,
        redirects,
        method,
        body,
        raw: deliver_raw,
        player_cache,
    })
}

fn parse_internal_channel(raw: RawChannel) -> Result<InternalChannel, String> {
    if raw.url.is_some()
        || raw.secret.is_some()
        || !raw.params.is_empty()
        || raw.method.is_some()
        || raw.cache_s.is_some()
        || raw.min_interval_s.is_some()
        || raw.max_bytes.is_some()
        || raw.content_types.is_some()
        || raw.redirects.is_some()
        || raw.component.is_some()
        || raw.schedule_s.is_some()
        || raw.public.is_some()
        || raw.body.is_some()
        || raw.deliver.is_some()
    {
        return Err("host_api_read channels only name a provider and a channel".into());
    }
    let provider = raw.provider.ok_or_else(|| "channel needs a provider".to_string())?;
    validate_id(&provider).map_err(|_| "provider is not a valid add-on id".to_string())?;
    let channel = raw.channel.ok_or_else(|| "channel needs a provider channel".to_string())?;
    if !is_channel_name(&channel) {
        return Err("provider channel name is invalid".into());
    }
    let player_cache = parse_player_cache(raw.player_cache.as_deref())?;
    Ok(InternalChannel { name: raw.name, provider, channel, player_cache })
}

fn parse_provider_channel(raw: RawChannel) -> Result<ProviderChannel, String> {
    if raw.url.is_some()
        || raw.secret.is_some()
        || raw.method.is_some()
        || raw.max_bytes.is_some()
        || raw.content_types.is_some()
        || raw.redirects.is_some()
        || raw.provider.is_some()
        || raw.channel.is_some()
        || raw.body.is_some()
        || raw.deliver.is_some()
    {
        return Err("widget_provide channels only name a component, parameters and cache settings".into());
    }
    let component = raw.component.ok_or_else(|| "channel needs a component".to_string())?;
    validate_id(&component).map_err(|_| "component is not a valid component id".to_string())?;
    if raw.params.len() > MAX_PARAMS {
        return Err("too many channel parameters".into());
    }
    let mut params = BTreeMap::new();
    for (name, spec) in raw.params {
        params.insert(name.clone(), parse_param(&name, spec)?);
    }
    let cache_s = raw.cache_s.unwrap_or(DEFAULT_CACHE_S);
    if !(1..=MAX_CACHE_S).contains(&cache_s) {
        return Err("cache_s must be 1-3600".into());
    }
    let min_interval_s = raw.min_interval_s.unwrap_or(DEFAULT_MIN_INTERVAL_S);
    if min_interval_s > 3600 {
        return Err("min_interval_s must be at most 3600".into());
    }
    let schedule_s = match raw.schedule_s {
        None => None,
        Some(s) if !(30..=86_400).contains(&s) => return Err("schedule_s must be 30-86400".into()),
        Some(s) => {
            if check_param_values(&params, &BTreeMap::new()).is_err() {
                return Err("a scheduled channel cannot have required parameters without defaults".into());
            }
            Some(s)
        }
    };
    let player_cache = parse_player_cache(raw.player_cache.as_deref())?;
    Ok(ProviderChannel {
        name: raw.name,
        component,
        params,
        cache_s,
        min_interval_s,
        schedule_s,
        public: raw.public.unwrap_or(false),
        player_cache,
    })
}

/// Parse the channels an add-on may publish to (`events_publish`).  Pure; called from manifest validation.
pub fn parse_publications(capabilities: &[Capability]) -> PkgResult<Vec<PublishDecl>> {
    let mut out: Vec<PublishDecl> = Vec::new();
    for capability in capabilities.iter().filter(|c| c.kind == PUBLISH_CAPABILITY) {
        let Some(value) = capability.params.get("channels") else { continue };
        let raws: Vec<RawPublish> =
            serde_json::from_value(value.clone()).map_err(|e| bad(format!("published channels are not valid: {e}")))?;
        for raw in raws {
            let fail = |m: &str| bad(format!("published channel '{}': {m}", raw.name));
            if !is_channel_name(&raw.name) {
                return Err(bad("channel names are 1-32 chars of [a-z0-9_-], starting with a letter"));
            }
            if out.iter().any(|p| p.name == raw.name) {
                return Err(fail("declared twice"));
            }
            let max_bytes = raw.max_bytes.unwrap_or(DEFAULT_PUBLISH_BYTES);
            if !(16..=MAX_PUBLISH_BYTES).contains(&max_bytes) {
                return Err(fail("max_bytes must be 16-262144"));
            }
            let min_interval_s = raw.min_interval_s.unwrap_or(DEFAULT_MIN_INTERVAL_S);
            if min_interval_s > 3600 {
                return Err(fail("min_interval_s must be at most 3600"));
            }
            if raw.allow.is_empty() || raw.allow.len() > MAX_PUBLISH_ALLOW {
                return Err(fail("allow must list 1-16 add-on ids (there is no wildcard)"));
            }
            let mut allow = BTreeSet::new();
            for id in &raw.allow {
                validate_id(id).map_err(|_| fail("allow entries must be valid add-on ids"))?;
                allow.insert(id.clone());
            }
            out.push(PublishDecl { name: raw.name.clone(), max_bytes, min_interval_s, allow: allow.into_iter().collect() });
            if out.len() > MAX_CHANNELS {
                return Err(bad("too many published channels"));
            }
        }
    }
    Ok(out)
}

/// Parse and validate every channel the manifest declares.  Called from
/// `PackageManifest::validate`, so a package with a bad declaration cannot even
/// be packed, signed or installed.
pub fn parse_channels(capabilities: &[Capability]) -> PkgResult<Vec<ChannelDecl>> {
    let mut out = Vec::new();
    let mut names = BTreeSet::new();
    for capability in capabilities {
        let Some(value) = capability.params.get("channels") else { continue };
        if capability.kind == PUBLISH_CAPABILITY {
            continue; // parsed by `parse_publications`
        }
        let is_http = capability.kind == HTTP_CHANNEL_CAPABILITY;
        let is_internal = capability.kind == INTERNAL_CHANNEL_CAPABILITY;
        let is_provider = capability.kind == PROVIDER_CHANNEL_CAPABILITY;
        if !is_http && !is_internal && !is_provider {
            return Err(bad(format!("capability '{}' cannot declare channels", capability.kind)));
        }
        let raws: Vec<RawChannel> =
            serde_json::from_value(value.clone()).map_err(|e| bad(format!("channels are not valid: {e}")))?;
        for raw in raws {
            if !is_channel_name(&raw.name) {
                return Err(bad("channel names are 1-32 chars of [a-z0-9_-], starting with a letter"));
            }
            if !names.insert(raw.name.clone()) {
                return Err(bad(format!("duplicate channel '{}'", raw.name)));
            }
            let name = raw.name.clone();
            let decl = if is_http {
                parse_http_channel(raw).map(ChannelDecl::Http)
            } else if is_provider {
                parse_provider_channel(raw).map(ChannelDecl::Provider)
            } else {
                parse_internal_channel(raw).map(ChannelDecl::Internal)
            };
            out.push(decl.map_err(|e| bad(format!("channel '{name}': {e}")))?);
            // Provider-only raw egress channels (Phase 4) may number up to MAX_EGRESS_CHANNELS; everything
            // else (widget-reachable http, provider and internal channels) keeps the original MAX_CHANNELS cap.
            let raw_egress = out.iter().filter(|d| matches!(d, ChannelDecl::Http(h) if h.raw)).count();
            if raw_egress > MAX_EGRESS_CHANNELS || out.len() - raw_egress > MAX_CHANNELS {
                return Err(bad("too many channels"));
            }
        }
    }
    Ok(out)
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Validate widget-supplied parameters against declarations (unknown names are rejected, required ones
/// must be present, defaults apply) and return the canonical values.
pub fn check_param_values(
    params: &BTreeMap<String, ParamSpec>,
    supplied: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    for name in supplied.keys() {
        if !params.contains_key(name) {
            return Err(format!("unknown parameter '{name}'"));
        }
    }
    let mut out = BTreeMap::new();
    for (name, spec) in params {
        let raw = match supplied.get(name) {
            Some(v) => v.clone(),
            None => match (&spec.default, spec.required) {
                (Some(d), _) => d.clone(),
                (None, true) => return Err(format!("missing parameter '{name}'")),
                (None, false) => continue,
            },
        };
        let value = spec.validate_value(&raw).map_err(|e| format!("parameter '{name}': {e}"))?;
        out.insert(name.clone(), value);
    }
    Ok(out)
}

impl ProviderChannel {
    pub fn check_params(&self, supplied: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, String> {
        check_param_values(&self.params, supplied)
    }
}

impl HttpChannel {
    /// Validate the widget-supplied `params` against the declaration (unknown
    /// names are rejected, required ones must be present, defaults apply) and
    /// return the canonical values.
    pub fn check_params(&self, supplied: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, String> {
        check_param_values(&self.params, supplied)
    }

    /// Build the request URL from already-validated values.  Optional parameters
    /// that were not supplied leave their `key={name}` query pair out entirely.
    pub fn render_url(&self, values: &BTreeMap<String, String>) -> Result<String, String> {
        let (path, query) = match self.url_template.find('?') {
            Some(i) => (&self.url_template[..i], Some(&self.url_template[i + 1..])),
            None => (self.url_template.as_str(), None),
        };
        let fill = |part: &str, drop_missing: bool| -> Result<Option<String>, String> {
            let mut out = String::new();
            let mut rest = part;
            while let Some(start) = rest.find('{') {
                out.push_str(&rest[..start]);
                let end = rest[start..].find('}').ok_or("unclosed placeholder")? + start;
                let name = &rest[start + 1..end];
                match values.get(name) {
                    Some(v) => out.push_str(&percent_encode(v)),
                    None if drop_missing => return Ok(None),
                    None => return Err(format!("missing parameter '{name}'")),
                }
                rest = &rest[end + 1..];
            }
            out.push_str(rest);
            Ok(Some(out))
        };
        let mut url = fill(path, false)?.unwrap_or_default();
        if let Some(query) = query {
            let mut pairs = Vec::new();
            for pair in query.split('&').filter(|p| !p.is_empty()) {
                if let Some(filled) = fill(pair, true)? {
                    pairs.push(filled);
                }
            }
            if !pairs.is_empty() {
                url.push('?');
                url.push_str(&pairs.join("&"));
            }
        }
        Ok(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn caps(value: serde_json::Value) -> Vec<Capability> {
        serde_json::from_value(value).unwrap()
    }

    fn http(channel: serde_json::Value) -> PkgResult<Vec<ChannelDecl>> {
        parse_channels(&caps(json!([{ "kind": "network_egress", "channels": [channel] }])))
    }

    fn ok_channel() -> serde_json::Value {
        json!({
            "name": "forecast",
            "url": "https://api.weather.gov/points/{lat},{lon}/forecast?units={units}",
            "params": {
                "lat": { "type": "number", "min": -90, "max": 90 },
                "lon": { "type": "number", "min": -180, "max": 180 },
                "units": { "type": "enum", "values": ["us", "si"], "default": "us", "required": false }
            },
            "cache_s": 60
        })
    }

    #[test]
    fn parses_a_valid_http_channel_and_renders_the_url() {
        let decls = http(ok_channel()).unwrap();
        let ChannelDecl::Http(c) = &decls[0] else { panic!() };
        assert_eq!((c.host.as_str(), c.port, c.cache_s), ("api.weather.gov", 443, 60));
        let values = c
            .check_params(&BTreeMap::from([("lat".to_string(), "40.5".to_string()), ("lon".to_string(), "-75".to_string())]))
            .unwrap();
        assert_eq!(values["units"], "us", "default applies");
        assert_eq!(
            c.render_url(&values).unwrap(),
            "https://api.weather.gov/points/40.5,-75/forecast?units=us"
        );
        // An omitted optional parameter drops its query pair.
        let mut v2 = values.clone();
        v2.remove("units");
        assert_eq!(c.render_url(&v2).unwrap(), "https://api.weather.gov/points/40.5,-75/forecast");
    }

    #[test]
    fn rejects_urls_that_could_reach_other_hosts_or_networks() {
        for url in [
            "http://api.example.com/x",
            "https://127.0.0.1/x",
            "https://2130706433/x",
            "https://0x7f.0.0.1/x",
            "https://localhost/x",
            "https://printer.local/x",
            "https://foo.internal/x",
            "https://user@api.example.com/x",
            "https://user:pw@api.example.com/x",
            "https://api.example.com:22/x",
            "https://api.example.com:80/x",
            "https://[::1]/x",
            "https://{host}.example.com/x",
            "https://api.example.com{path}",
            "https://api.example.com/x#frag",
            "https://api.example.com/%2e%2e/x",
            "https://api.example.com/../x",
            "https://api.example.com/a b",
            "https://api.example.com/a\\b",
            "https://API.example.com/x",
            "https://exa_mple.com/x",
            "https://example/x",
            "ftp://api.example.com/x",
            "//api.example.com/x",
        ] {
            let err = http(json!({ "name": "c", "url": url })).unwrap_err();
            assert_eq!(err.code, "invalid_manifest", "{url} should be rejected");
        }
        // Accepted shapes.
        for url in ["https://api.example.com", "https://api.example.com/", "https://a.b.example.com:8443/x?y=1"] {
            http(json!({ "name": "c", "url": url })).unwrap_or_else(|e| panic!("{url}: {e}"));
        }
    }

    #[test]
    fn placeholders_and_parameters_must_match_exactly() {
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/{x}" })).is_err(), "undeclared placeholder");
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/", "params": { "x": { "type": "string" } } })).is_err(), "unused parameter");
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/{x", "params": { "x": { "type": "string" } } })).is_err());
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/x}", "params": {} })).is_err());
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/{X}", "params": { "X": { "type": "string" } } })).is_err());
    }

    #[test]
    fn parameter_values_are_validated_and_encoded() {
        let decls = http(json!({
            "name": "c", "url": "https://a.example.com/s/{q}?n={n}&k={k}",
            "params": {
                "q": { "type": "string", "max_len": 9 },
                "n": { "type": "integer", "min": 1, "max": 10 },
                "k": { "type": "enum", "values": ["a", "b"] }
            }
        }))
        .unwrap();
        let ChannelDecl::Http(c) = &decls[0] else { panic!() };
        let mut supplied = BTreeMap::from([
            ("q".to_string(), "a/b?c#d%e".to_string()),
            ("n".to_string(), "3".to_string()),
            ("k".to_string(), "a".to_string()),
        ]);
        let values = c.check_params(&supplied).unwrap();
        assert_eq!(c.render_url(&values).unwrap(), "https://a.example.com/s/a%2Fb%3Fc%23d%25e?n=3&k=a");
        for (name, bad) in [("q", ".."), ("q", "."), ("q", "1234567890"), ("q", ""), ("q", "a\nb"), ("n", "0"), ("n", "11"), ("n", "1e3"), ("n", "x"), ("k", "c")] {
            let mut s = supplied.clone();
            s.insert(name.to_string(), bad.to_string());
            assert!(c.check_params(&s).is_err(), "{name}={bad:?} should be rejected");
        }
        supplied.insert("extra".into(), "1".into());
        assert!(c.check_params(&supplied).is_err(), "unknown parameter");
        supplied.remove("extra");
        supplied.remove("q");
        assert!(c.check_params(&supplied).is_err(), "missing required parameter");
    }

    #[test]
    fn secrets_are_slots_with_a_fixed_safe_placement() {
        let make = |placement: &str, url: &str| {
            http(json!({ "name": "c", "url": url, "secret": { "slot": "api_key", "as": placement } }))
        };
        assert!(make("query:key", "https://a.example.com/x").is_ok());
        assert!(make("header:X-Api-Key", "https://a.example.com/x").is_ok());
        assert!(make("bearer", "https://a.example.com/x").is_ok());
        assert!(make("basic", "https://a.example.com/x").is_ok());
        for bad in ["header:Host", "header:Cookie", "header:X Bad", "header:", "query:", "query:a=b", "body", "header:content-length"] {
            assert!(make(bad, "https://a.example.com/x").is_err(), "{bad}");
        }
        assert!(make("query:key", "https://a.example.com/x?key=1").is_err(), "template already sets the parameter");
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/", "secret": { "slot": "Bad Slot", "as": "bearer" } })).is_err());
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/", "secret": { "slot": "k", "as": "bearer", "value": "hunter2" } })).is_err(), "no secret values in manifests");
    }

    #[test]
    fn limits_names_and_capability_placement_are_enforced() {
        assert!(http(json!({ "name": "Bad", "url": "https://a.example.com/" })).is_err());
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/", "cache_s": 0 })).is_err());
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/", "cache_s": 99999 })).is_err());
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/", "max_bytes": 5 })).is_err());
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/", "max_bytes": 99999999 })).is_err());
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/", "method": "POST" })).is_err());
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/", "redirects": "any" })).is_err());
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/", "content_types": ["*/*"] })).is_err());
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/", "mystery": 1 })).is_err());
        assert!(parse_channels(&caps(json!([{ "kind": "addon_storage", "channels": [] }]))).is_err());
        let dup = caps(json!([{ "kind": "network_egress", "channels": [
            { "name": "c", "url": "https://a.example.com/" }, { "name": "c", "url": "https://b.example.com/" } ] }]));
        assert!(parse_channels(&dup).is_err());
        let many: Vec<_> = (0..17).map(|i| json!({ "name": format!("c{i}"), "url": "https://a.example.com/" })).collect();
        assert!(parse_channels(&caps(json!([{ "kind": "network_egress", "channels": many }]))).is_err());
        let raw = |n: usize| -> Vec<_> { (0..n).map(|i| json!({ "name": format!("r{i}"), "url": "https://a.example.com/",
            "deliver": "raw", "content_types": ["*/*"] })).collect() };
        assert!(parse_channels(&caps(json!([{ "kind": "network_egress", "channels": raw(MAX_EGRESS_CHANNELS) }]))).is_ok());
        assert!(parse_channels(&caps(json!([{ "kind": "network_egress", "channels": raw(MAX_EGRESS_CHANNELS + 1) }]))).is_err());
    }

    #[test]
    fn post_and_raw_channels_parse_with_their_limits() {
        let u = "https://a.example.com/q";
        let decl = http(json!({ "name": "p", "url": u, "method": "POST", "body": { "draw": 1, "length": 1000 } })).unwrap();
        let ChannelDecl::Http(h) = &decl[0] else { panic!("http") };
        assert_eq!(h.method, HttpMethod::Post);
        assert_eq!(h.body.as_deref(), Some(r#"{"draw":1,"length":1000}"#));
        assert!(!h.raw);
        assert!(http(json!({ "name": "p", "url": u, "body": {} })).is_err(), "GET with a body");
        assert!(http(json!({ "name": "p", "url": u, "method": "POST", "body": "x" })).is_err(), "scalar body");
        assert!(http(json!({ "name": "p", "url": u, "method": "POST", "body": { "a": "x".repeat(5000) } })).is_err());
        assert!(http(json!({ "name": "p", "url": u, "method": "POST", "body": {}, "redirects": "same_host" })).is_err());
        assert!(http(json!({ "name": "p", "url": u, "method": "PUT", "body": {} })).is_err());
        let decl = http(json!({ "name": "r", "url": u, "deliver": "raw", "content_types": ["*/*"], "max_bytes": 4194304 })).unwrap();
        let ChannelDecl::Http(h) = &decl[0] else { panic!("http") };
        assert!(h.raw);
        assert_eq!(h.max_bytes, MAX_RAW_MAX_BYTES);
        assert!(http(json!({ "name": "r", "url": u, "deliver": "raw", "max_bytes": 4194305 })).is_err());
        assert!(http(json!({ "name": "r", "url": u, "max_bytes": 2097152 })).is_err(), "parsed keeps the 1 MiB cap");
        assert!(http(json!({ "name": "r", "url": u, "deliver": "bytes" })).is_err());
        let prov = caps(json!([{ "kind": "widget_provide", "channels": [{ "name": "x", "component": "p", "deliver": "raw" }] }]));
        let ok = caps(json!([{ "kind": "widget_provide", "channels": [{ "name": "x", "component": "p" }] }]));
        assert!(parse_channels(&ok).is_ok());
        assert!(parse_channels(&prov).is_err());
    }

    #[test]
    fn internal_calendar_channel_is_declared_without_network_fields() {
        let ok = caps(json!([{ "kind": "host_api_read", "scope": "calendar",
            "channels": [{ "name": "calendar", "provider": "screentra.calendar", "channel": "events" }] }]));
        let decls = parse_channels(&ok).unwrap();
        assert_eq!(decls[0].required_capability(), "host_api_read");
        for extra in [json!({ "url": "https://a.example.com/" }), json!({ "cache_s": 5 }), json!({ "secret": { "slot": "k", "as": "bearer" } })] {
            let mut ch = json!({ "name": "calendar", "provider": "screentra.calendar", "channel": "events" });
            ch.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            assert!(parse_channels(&caps(json!([{ "kind": "host_api_read", "channels": [ch] }]))).is_err());
        }
        for bad in [json!({ "name": "c", "channel": "events" }), json!({ "name": "c", "provider": "Bad Id", "channel": "events" }), json!({ "name": "c", "provider": "a.b", "channel": "Bad" })] {
            assert!(parse_channels(&caps(json!([{ "kind": "host_api_read", "channels": [bad] }]))).is_err());
        }
        // An http channel cannot name a provider.
        assert!(http(json!({ "name": "c", "url": "https://a.example.com/", "provider": "x.y" })).is_err());
    }

    #[test]
    fn parses_player_cache_on_channels_and_rejects_invalid_values() {
        let decls = http(json!({ "name": "forecast", "url": "https://api.weather.gov/x", "cache_s": 60, "player_cache": "cacheable" })).unwrap();
        assert_eq!(decls[0].declared_player_cache(), Some(PlayerCachePolicy::Cacheable));
        let decls = http(json!({ "name": "forecast", "url": "https://api.weather.gov/x", "cache_s": 60, "player_cache": "live-only" })).unwrap();
        assert_eq!(decls[0].declared_player_cache(), Some(PlayerCachePolicy::LiveOnly));
        assert!(http(json!({ "name": "forecast", "url": "https://api.weather.gov/x", "player_cache": "forever" })).is_err());
        assert!(http(json!({ "name": "forecast", "url": "https://api.weather.gov/x", "player_cache": "Cacheable" })).is_err());
        let omitted = http(ok_channel()).unwrap();
        assert_eq!(omitted[0].declared_player_cache(), None);

        let provider = parse_channels(&caps(json!([{ "kind": "widget_provide", "channels": [{ "name": "forecast", "component": "nws", "cache_s": 300, "player_cache": "live-only" }] }]))).unwrap();
        assert_eq!(provider[0].declared_player_cache(), Some(PlayerCachePolicy::LiveOnly));
        let internal = parse_channels(&caps(json!([{ "kind": "host_api_read", "channels": [{ "name": "calendar", "provider": "screentra.calendar", "channel": "events", "player_cache": "cacheable" }] }]))).unwrap();
        assert_eq!(internal[0].declared_player_cache(), Some(PlayerCachePolicy::Cacheable));
    }

    #[test]
    fn player_cache_channel_override_beats_addon_default() {
        assert_eq!(
            resolve_player_cache(Some(PlayerCachePolicy::LiveOnly), Some(PlayerCachePolicy::Cacheable), false, true),
            PlayerCachePolicy::Cacheable
        );
        assert_eq!(
            resolve_player_cache(Some(PlayerCachePolicy::Cacheable), Some(PlayerCachePolicy::LiveOnly), false, true),
            PlayerCachePolicy::LiveOnly
        );
        assert_eq!(
            resolve_player_cache(Some(PlayerCachePolicy::LiveOnly), None, false, true),
            PlayerCachePolicy::LiveOnly
        );
    }

    #[test]
    fn player_cache_defaults_follow_cache_s_and_live_media() {
        assert_eq!(resolve_player_cache(None, None, false, true), PlayerCachePolicy::Cacheable);
        assert_eq!(resolve_player_cache(None, None, false, false), PlayerCachePolicy::LiveOnly);
        assert_eq!(resolve_player_cache(None, None, true, true), PlayerCachePolicy::LiveOnly);

        let weather: PackageManifest = serde_json::from_value(json!({
            "schema_version": 2, "id": "screentra.weather", "name": "Weather", "version": "1.0.0",
            "components": [{ "type": "widget", "id": "forecast", "entry": "web/index.html" }],
            "capabilities": [{ "kind": "widget_provide", "channels": [{ "name": "forecast", "component": "nws", "cache_s": 300 }] }]
        })).unwrap();
        let weather_channels = parse_channels(&weather.capabilities).unwrap();
        assert_eq!(resolve_addon_player_cache(&weather, &weather_channels), PlayerCachePolicy::Cacheable);
        assert_eq!(
            resolve_player_cache(weather.player_cache, weather_channels[0].declared_player_cache(), addon_is_live_media(&weather, &weather_channels), weather_channels[0].has_cache_s()),
            PlayerCachePolicy::Cacheable
        );

        let camera: PackageManifest = serde_json::from_value(json!({
            "schema_version": 2, "id": "screentra.camera", "name": "Cameras", "version": "1.0.0",
            "components": [
                { "type": "service", "id": "relay", "exec": ["bin/relay"] },
                { "type": "widget", "id": "view", "entry": "web/index.html" }
            ],
            "capabilities": [{ "kind": "service_runtime", "services": [{ "component": "relay" }] }]
        })).unwrap();
        let camera_channels = parse_channels(&camera.capabilities).unwrap();
        assert!(addon_is_live_media(&camera, &camera_channels));
        assert_eq!(resolve_addon_player_cache(&camera, &camera_channels), PlayerCachePolicy::LiveOnly);
    }
}
