//! CAP 1.2 / NWS weather alert poller for core emergency alerts.
//!
//! Feeds live in `emergency_cap_feeds`. Exactly one node polls: the process
//! that holds the Postgres advisory lock `screentra.job.emergency_cap_poller`.
//! Parsed alerts go through [`crate::emergency::create_alert_record`] and
//! [`crate::emergency::clear_alert_record`] with `source=cap`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::Json as AxumJson,
    Extension,
};
use chrono::{Duration as ChronoDuration, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::api::ClientRepository;
use crate::content_expiry::parse_timestamp_utc;
use crate::emergency::{
    self, clear_alert_record, clients_for_tag, create_alert_record, find_active_cap_alert,
    find_alert_by_cap_external_id, http_error, internal, load_alert_rows, template_by_id,
    update_alert_record, CreateAlertSpec, SCOPE_ALL, SCOPE_BUILDING, SCOPE_CLIENTS, SCOPE_SITE,
    SOURCE_CAP,
};
use crate::middleware::AuthenticatedPrincipal;

pub const KIND_NWS: &str = "nws";
pub const KIND_CAP_URL: &str = "cap_url";
pub const MIN_POLL_SECONDS: i32 = 30;
pub const DEFAULT_POLL_SECONDS: i32 = 60;
pub const MAX_FEED_BYTES: usize = 2 * 1024 * 1024;
pub const FETCH_TIMEOUT_SECS: u64 = 15;
const LOCK_HOLDER_KEY: &str = "emergency_cap_lock_holder";
const USER_AGENT_KEY: &str = "nws_user_agent";
const DEFAULT_USER_AGENT: &str =
    "ScreentraCast/0.1.22 (CAP weather alerts; contact=admin@localhost)";
const NWS_ACTIVE_URL: &str = "https://api.weather.gov/alerts/active";

type FetchFuture = Pin<Box<dyn Future<Output = Result<FetchResponse, String>> + Send>>;

#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub url: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub user_agent: String,
    pub accept: String,
}

#[derive(Debug, Clone)]
pub struct FetchResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

pub trait CapFetcher: Send + Sync {
    fn fetch(&self, request: FetchRequest) -> FetchFuture;
}

#[derive(Clone)]
struct HttpFetcher;

impl CapFetcher for HttpFetcher {
    fn fetch(&self, request: FetchRequest) -> FetchFuture {
        Box::pin(async move { http_fetch(request).await })
    }
}

static TEST_FETCHER: OnceLock<Mutex<Option<Arc<dyn CapFetcher>>>> = OnceLock::new();
static LOCK_HOLDER: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn test_fetcher_slot() -> &'static Mutex<Option<Arc<dyn CapFetcher>>> {
    TEST_FETCHER.get_or_init(|| Mutex::new(None))
}

fn lock_holder_slot() -> &'static Mutex<Option<String>> {
    LOCK_HOLDER.get_or_init(|| Mutex::new(None))
}

#[cfg(test)]
pub fn set_test_fetcher(fetcher: Option<Arc<dyn CapFetcher>>) {
    *test_fetcher_slot().lock().expect("fetcher lock") = fetcher;
}

fn current_fetcher() -> Arc<dyn CapFetcher> {
    test_fetcher_slot()
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .unwrap_or_else(|| Arc::new(HttpFetcher))
}

#[derive(Debug, Clone)]
pub struct CapFeedRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub url: Option<String>,
    pub nws_zones: Option<String>,
    pub nws_counties: Option<String>,
    pub nws_same: Option<String>,
    pub nws_fips: Option<String>,
    pub nws_area: Option<String>,
    pub nws_point: Option<String>,
    pub enabled: bool,
    pub poll_interval_seconds: i32,
    pub min_severity: String,
    pub allowed_event_types: Option<String>,
    pub event_template_mapping: Option<String>,
    pub default_priority: i32,
    pub auto_clear: bool,
    pub allow_test: bool,
    pub created_by: Option<String>,
    pub created_at: String,
    pub last_polled_at: Option<String>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub consecutive_failures: i32,
    pub backoff_until: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AreaMappingRow {
    pub id: String,
    pub feed_id: String,
    pub area_type: String,
    pub area_value: Option<String>,
    pub target_scope: String,
    pub target_value: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CapArea {
    pub ugc: Vec<String>,
    pub same: Vec<String>,
    pub fips: Vec<String>,
    pub polygons: Vec<Vec<(f64, f64)>>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ParsedCapAlert {
    pub identifier: String,
    pub sent: Option<String>,
    pub status: String,
    pub msg_type: String,
    pub event: String,
    pub severity: String,
    pub urgency: String,
    pub certainty: String,
    pub headline: String,
    pub description: String,
    pub instruction: String,
    pub effective: Option<String>,
    pub onset: Option<String>,
    pub expires: Option<String>,
    pub references: Vec<String>,
    pub areas: Vec<CapArea>,
}

#[derive(Debug, Deserialize)]
pub struct AreaMappingInput {
    #[serde(default)]
    pub area_type: Option<String>,
    #[serde(default)]
    pub area_value: Option<String>,
    #[serde(default)]
    pub target_scope: Option<String>,
    #[serde(default)]
    pub target_value: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct FeedWriteRequest {
    pub name: Option<String>,
    pub kind: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub nws_zones: Option<Value>,
    #[serde(default)]
    pub nws_counties: Option<Value>,
    #[serde(default)]
    pub nws_same: Option<Value>,
    #[serde(default)]
    pub nws_fips: Option<Value>,
    #[serde(default)]
    pub nws_area: Option<String>,
    #[serde(default)]
    pub nws_point: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub poll_interval_seconds: Option<i32>,
    #[serde(default)]
    pub min_severity: Option<String>,
    #[serde(default)]
    pub allowed_event_types: Option<Value>,
    #[serde(default)]
    pub event_template_mapping: Option<Value>,
    #[serde(default)]
    pub default_priority: Option<i32>,
    #[serde(default)]
    pub auto_clear: Option<bool>,
    #[serde(default)]
    pub allow_test: Option<bool>,
    #[serde(default)]
    pub mappings: Option<Vec<AreaMappingInput>>,
}

fn store(repository: &ClientRepository) -> std::sync::Arc<crate::postgres::PostgresStore> {
    emergency::store(repository)
}

fn admin_only(principal: &AuthenticatedPrincipal) -> Result<(), (StatusCode, String)> {
    if principal.role == "admin" {
        Ok(())
    } else {
        Err(http_error(
            StatusCode::FORBIDDEN,
            "Only an administrator can manage CAP feeds",
        ))
    }
}

pub fn node_id() -> String {
    let host = std::env::var("HOSTNAME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| sysinfo::System::host_name())
        .unwrap_or_else(|| "unknown".into());
    format!("{host}:{}", std::process::id())
}

pub fn nws_user_agent() -> String {
    if let Ok(value) = std::env::var("SCREENTRA_NWS_USER_AGENT") {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_USER_AGENT.to_string()
}

async fn configured_user_agent(repository: &ClientRepository) -> String {
    if let Ok(Some((json, _))) = store(repository)
        .get_server_runtime_state(USER_AGENT_KEY)
        .await
    {
        if let Ok(Value::String(value)) = serde_json::from_str::<Value>(&json) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        let trimmed = json.trim().trim_matches('"');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    nws_user_agent()
}

async fn http_fetch(request: FetchRequest) -> Result<FetchResponse, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(FETCH_TIMEOUT_SECS))
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()
        .map_err(|error| format!("http client: {error}"))?;
    let mut builder = client
        .get(&request.url)
        .header("User-Agent", request.user_agent)
        .header("Accept", request.accept);
    if let Some(etag) = request.etag.as_deref().filter(|value| !value.is_empty()) {
        builder = builder.header("If-None-Match", etag);
    }
    if let Some(modified) = request
        .last_modified
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        builder = builder.header("If-Modified-Since", modified);
    }
    let response = builder
        .send()
        .await
        .map_err(|error| format!("fetch failed: {error}"))?;
    let status = response.status().as_u16();
    let etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    let last_modified = response
        .headers()
        .get("last-modified")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    let body = response
        .bytes()
        .await
        .map_err(|error| format!("read body: {error}"))?;
    if body.len() > MAX_FEED_BYTES {
        return Err("feed body exceeds 2 MiB".into());
    }
    Ok(FetchResponse {
        status,
        body: body.to_vec(),
        etag,
        last_modified,
    })
}

fn split_codes(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or("")
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| item.to_ascii_uppercase())
        .collect()
}

fn encode_codes(value: Option<&Value>) -> Option<String> {
    let value = value?;
    let codes = match value {
        Value::String(text) => split_codes(Some(text)),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str())
            .flat_map(|item| split_codes(Some(item)))
            .collect(),
        _ => Vec::new(),
    };
    if codes.is_empty() {
        None
    } else {
        Some(codes.join(","))
    }
}

fn parse_json_list(raw: Option<&str>) -> Option<Vec<String>> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(list) = serde_json::from_str::<Vec<String>>(raw) {
        return Some(list);
    }
    Some(split_codes(Some(raw)))
}

fn parse_json_map(raw: Option<&str>) -> HashMap<String, String> {
    raw.and_then(|text| serde_json::from_str::<HashMap<String, String>>(text).ok())
        .unwrap_or_default()
}

pub fn nws_feed_url(feed: &CapFeedRow) -> Result<String, String> {
    if let Some(url) = feed
        .url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Ok(url.to_string());
    }
    let mut params = vec!["status=actual".to_string()];
    let mut zones = split_codes(feed.nws_zones.as_deref());
    zones.extend(split_codes(feed.nws_counties.as_deref()));
    if !zones.is_empty() {
        params.push(format!("zone={}", zones.join(",")));
    }
    if let Some(area) = feed
        .nws_area
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        params.push(format!("area={}", area.to_ascii_uppercase()));
    }
    if let Some(point) = feed
        .nws_point
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        params.push(format!("point={point}"));
    }
    if params.len() == 1 {
        return Err("NWS feed needs zones, counties, area, point, or a URL override".into());
    }
    Ok(format!("{NWS_ACTIVE_URL}?{}", params.join("&")))
}

pub fn feed_url(feed: &CapFeedRow) -> Result<String, String> {
    match feed.kind.as_str() {
        KIND_NWS => nws_feed_url(feed),
        KIND_CAP_URL => feed
            .url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| "CAP URL feed requires url".into()),
        _ => Err("invalid feed kind".into()),
    }
}

fn validate_http_url(url: &str) -> Result<(), (StatusCode, String)> {
    let parsed = url::Url::parse(url)
        .map_err(|_| http_error(StatusCode::BAD_REQUEST, "invalid feed url"))?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return Err(http_error(
            StatusCode::BAD_REQUEST,
            "feed url must be http or https",
        ));
    }
    Ok(())
}

fn severity_rank(value: &str) -> i32 {
    match value.trim().to_ascii_lowercase().as_str() {
        "extreme" | "critical" => 4,
        "severe" | "high" => 3,
        "moderate" | "warning" => 2,
        "minor" | "info" => 1,
        _ => 0,
    }
}

pub fn map_cap_severity(value: &str) -> &'static str {
    match severity_rank(value) {
        4 => "critical",
        3 => "high",
        2 => "warning",
        _ => "info",
    }
}

fn default_template_for_event(event: &str) -> &'static str {
    let lower = event.to_ascii_lowercase();
    if lower.contains("tornado") {
        "shelter_in_place"
    } else if lower.contains("evacuat") {
        "evacuation"
    } else {
        "severe_weather"
    }
}

fn template_for_event(feed: &CapFeedRow, event: &str) -> crate::emergency::EmergencyTemplate {
    let mapping = parse_json_map(feed.event_template_mapping.as_deref());
    let id = mapping
        .get(event)
        .cloned()
        .or_else(|| {
            mapping.iter().find_map(|(key, value)| {
                if key.eq_ignore_ascii_case(event) {
                    Some(value.clone())
                } else {
                    None
                }
            })
        })
        .unwrap_or_else(|| default_template_for_event(event).to_string());
    template_by_id(&id).unwrap_or_else(|| template_by_id("severe_weather").expect("template"))
}

fn local_name(tag: &str) -> &str {
    tag.rsplit(':').next().unwrap_or(tag)
}

fn decode_xml(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn find_elements<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let lower = xml.to_ascii_lowercase();
    let needle = name.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find('<') {
        let start = pos + rel;
        let rest = &xml[start + 1..];
        if rest.starts_with('/') || rest.starts_with('!') || rest.starts_with('?') {
            pos = start + 1;
            continue;
        }
        let tag_end = match rest.find('>') {
            Some(index) => index,
            None => break,
        };
        let raw_tag = rest[..tag_end].trim();
        let self_closing = raw_tag.ends_with('/');
        let tag_name = raw_tag
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        if local_name(tag_name).eq_ignore_ascii_case(&needle) {
            if self_closing {
                out.push("");
                pos = start + 1 + tag_end + 1;
                continue;
            }
            let content_start = start + 1 + tag_end + 1;
            if let Some(content) = slice_until_close(xml, content_start, tag_name) {
                out.push(content.0);
                pos = content.1;
                continue;
            }
        }
        pos = start + 1;
    }
    out
}

fn slice_until_close<'a>(
    xml: &'a str,
    content_start: usize,
    tag_name: &str,
) -> Option<(&'a str, usize)> {
    let open = format!("<{}", tag_name);
    let close = format!("</{}", tag_name);
    let lower = xml.to_ascii_lowercase();
    let open_l = open.to_ascii_lowercase();
    let close_l = close.to_ascii_lowercase();
    let mut depth = 1;
    let mut pos = content_start;
    while pos < xml.len() {
        let next_open = lower[pos..].find(&open_l).map(|index| pos + index);
        let next_close = lower[pos..].find(&close_l).map(|index| pos + index);
        match (next_open, next_close) {
            (_, None) => return None,
            (Some(open_at), Some(close_at)) if open_at < close_at => {
                depth += 1;
                pos = open_at + open.len();
            }
            (_, Some(close_at)) => {
                depth -= 1;
                if depth == 0 {
                    return Some((&xml[content_start..close_at], close_at + close.len()));
                }
                pos = close_at + close.len();
            }
        }
    }
    None
}

fn child_text(xml: &str, name: &str) -> String {
    find_elements(xml, name)
        .into_iter()
        .next()
        .map(|value| decode_xml(value.trim()))
        .unwrap_or_default()
}

fn parse_references(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split_whitespace() {
        let bits: Vec<&str> = part.split(',').collect();
        if bits.len() >= 2 {
            out.push(bits[1].trim().to_string());
        } else if !part.trim().is_empty() {
            out.push(part.trim().to_string());
        }
    }
    out
}

fn parse_cap_polygon(raw: &str) -> Vec<(f64, f64)> {
    raw.split_whitespace()
        .filter_map(|pair| {
            let mut parts = pair.split(',');
            let lat = parts.next()?.parse().ok()?;
            let lon = parts.next()?.parse().ok()?;
            Some((lat, lon))
        })
        .collect()
}

fn parse_cap_area(xml: &str) -> CapArea {
    let mut area = CapArea::default();
    for geocode in find_elements(xml, "geocode") {
        let name = child_text(geocode, "valueName").to_ascii_uppercase();
        let value = child_text(geocode, "value").to_ascii_uppercase();
        if value.is_empty() {
            continue;
        }
        if name.contains("UGC") {
            area.ugc.push(value);
        } else if name.contains("SAME") {
            area.same.push(value);
        } else if name.contains("FIPS") {
            area.fips.push(value);
        }
    }
    for polygon in find_elements(xml, "polygon") {
        let points = parse_cap_polygon(polygon);
        if points.len() >= 3 {
            area.polygons.push(points);
        }
    }
    area
}

fn parse_cap_alert_xml(xml: &str) -> Option<ParsedCapAlert> {
    let identifier = child_text(xml, "identifier");
    if identifier.is_empty() {
        return None;
    }
    let info = find_elements(xml, "info").into_iter().next().unwrap_or(xml);
    let mut areas: Vec<CapArea> = find_elements(info, "area")
        .into_iter()
        .map(parse_cap_area)
        .collect();
    if areas.is_empty() {
        areas.push(CapArea::default());
    }
    Some(ParsedCapAlert {
        identifier,
        sent: nonempty(child_text(xml, "sent")),
        status: child_text(xml, "status"),
        msg_type: child_text(xml, "msgType"),
        event: child_text(info, "event"),
        severity: child_text(info, "severity"),
        urgency: child_text(info, "urgency"),
        certainty: child_text(info, "certainty"),
        headline: child_text(info, "headline"),
        description: child_text(info, "description"),
        instruction: child_text(info, "instruction"),
        effective: nonempty(child_text(info, "effective")),
        onset: nonempty(child_text(info, "onset")),
        expires: nonempty(child_text(info, "expires")),
        references: parse_references(&child_text(xml, "references")),
        areas,
    })
}

fn nonempty(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn geojson_polygons(geometry: &Value) -> Vec<Vec<(f64, f64)>> {
    let mut out = Vec::new();
    let kind = geometry.get("type").and_then(Value::as_str).unwrap_or("");
    let coords = geometry.get("coordinates");
    match (kind, coords) {
        ("Polygon", Some(Value::Array(rings))) => {
            if let Some(Value::Array(ring)) = rings.first() {
                out.push(geojson_ring(ring));
            }
        }
        ("MultiPolygon", Some(Value::Array(polys))) => {
            for poly in polys {
                if let Some(rings) = poly.as_array() {
                    if let Some(Value::Array(ring)) = rings.first() {
                        out.push(geojson_ring(ring));
                    }
                }
            }
        }
        _ => {}
    }
    out.into_iter().filter(|ring| ring.len() >= 3).collect()
}

fn geojson_ring(ring: &[Value]) -> Vec<(f64, f64)> {
    ring.iter()
        .filter_map(|pair| {
            let lon = pair.get(0)?.as_f64()?;
            let lat = pair.get(1)?.as_f64()?;
            Some((lat, lon))
        })
        .collect()
}

fn json_string_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str())
            .map(|item| item.to_ascii_uppercase())
            .collect(),
        Some(Value::String(text)) => split_codes(Some(text)),
        _ => Vec::new(),
    }
}

fn parse_nws_references(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(text)) => parse_references(text),
        Some(Value::Array(items)) => items
            .iter()
            .flat_map(|item| {
                if let Some(id) = item.get("identifier").and_then(Value::as_str) {
                    vec![id.to_string()]
                } else if let Some(text) = item.as_str() {
                    parse_references(text)
                } else {
                    Vec::new()
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_nws_feature(feature: &Value) -> Option<ParsedCapAlert> {
    let props = feature.get("properties")?;
    let identifier = props
        .get("id")
        .and_then(Value::as_str)
        .or_else(|| feature.get("id").and_then(Value::as_str))?
        .to_string();
    let geocode = props.get("geocode");
    let mut area = CapArea {
        ugc: json_string_list(geocode.and_then(|item| item.get("UGC"))),
        same: json_string_list(geocode.and_then(|item| item.get("SAME"))),
        fips: json_string_list(geocode.and_then(|item| {
            item.get("FIPS6")
                .or_else(|| geocode.and_then(|g| g.get("FIPS")))
        })),
        polygons: feature
            .get("geometry")
            .map(geojson_polygons)
            .unwrap_or_default(),
    };
    if area.fips.is_empty() {
        area.fips = area.same.clone();
    }
    Some(ParsedCapAlert {
        identifier,
        sent: props
            .get("sent")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        status: props
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("Actual")
            .to_string(),
        msg_type: props
            .get("messageType")
            .and_then(Value::as_str)
            .unwrap_or("Alert")
            .to_string(),
        event: props
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        severity: props
            .get("severity")
            .and_then(Value::as_str)
            .unwrap_or("Unknown")
            .to_string(),
        urgency: props
            .get("urgency")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        certainty: props
            .get("certainty")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        headline: props
            .get("headline")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        description: props
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        instruction: props
            .get("instruction")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        effective: props
            .get("effective")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        onset: props
            .get("onset")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        expires: props
            .get("expires")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        references: parse_nws_references(props.get("references")),
        areas: vec![area],
    })
}

pub fn parse_feed_body(body: &[u8]) -> Result<Vec<ParsedCapAlert>, String> {
    let text = std::str::from_utf8(body).map_err(|_| "feed is not UTF-8".to_string())?;
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let value: Value =
            serde_json::from_str(trimmed).map_err(|error| format!("invalid GeoJSON: {error}"))?;
        let features = value
            .get("features")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| {
                if value.get("properties").is_some() {
                    vec![value.clone()]
                } else {
                    Vec::new()
                }
            });
        return Ok(features.iter().filter_map(parse_nws_feature).collect());
    }
    let mut alerts: Vec<ParsedCapAlert> = find_elements(text, "alert")
        .into_iter()
        .filter_map(parse_cap_alert_xml)
        .collect();
    if alerts.is_empty() {
        // ATOM entries may carry CAP fields without wrapping <alert>.
        for entry in find_elements(text, "entry") {
            if let Some(alert) = parse_cap_alert_xml(entry) {
                alerts.push(alert);
            }
        }
    }
    Ok(alerts)
}

pub fn point_in_polygon(lat: f64, lon: f64, polygon: &[(f64, f64)]) -> bool {
    if polygon.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = polygon.len() - 1;
    for i in 0..polygon.len() {
        let (ilat, ilon) = polygon[i];
        let (jlat, jlon) = polygon[j];
        let denom = jlon - ilon;
        let crosses = ((ilon > lon) != (jlon > lon))
            && (lat
                < (jlat - ilat) * (lon - ilon) / if denom == 0.0 { 1e-12 } else { denom } + ilat);
        if crosses {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn parse_point(raw: &str) -> Option<(f64, f64)> {
    let mut parts = raw.split(|ch: char| ch == ',' || ch.is_whitespace());
    let lat = parts.next()?.trim().parse().ok()?;
    let lon = parts
        .find(|item| !item.trim().is_empty())?
        .trim()
        .parse()
        .ok()?;
    Some((lat, lon))
}

fn parse_mapping_geometry(raw: &str) -> (Option<(f64, f64)>, Option<Vec<(f64, f64)>>) {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            if let Some(point) = value.get("point") {
                if let (Some(lat), Some(lon)) = (
                    point
                        .get(0)
                        .and_then(Value::as_f64)
                        .or_else(|| point.get("lat").and_then(Value::as_f64)),
                    point
                        .get(1)
                        .and_then(Value::as_f64)
                        .or_else(|| point.get("lon").and_then(Value::as_f64)),
                ) {
                    return (Some((lat, lon)), None);
                }
            }
            if let Some(Value::Array(points)) = value.get("polygon") {
                let ring: Vec<(f64, f64)> = points
                    .iter()
                    .filter_map(|pair| Some((pair.get(0)?.as_f64()?, pair.get(1)?.as_f64()?)))
                    .collect();
                if ring.len() >= 3 {
                    return (None, Some(ring));
                }
            }
        }
    }
    if let Some(point) = parse_point(trimmed) {
        return (Some(point), None);
    }
    let ring = parse_cap_polygon(trimmed);
    if ring.len() >= 3 {
        (None, Some(ring))
    } else {
        (None, None)
    }
}

fn polygons_intersect(left: &[(f64, f64)], right: &[(f64, f64)]) -> bool {
    left.iter()
        .any(|(lat, lon)| point_in_polygon(*lat, *lon, right))
        || right
            .iter()
            .any(|(lat, lon)| point_in_polygon(*lat, *lon, left))
}

fn ugc_kind(code: &str) -> &'static str {
    let bytes = code.as_bytes();
    if bytes.len() >= 3 && (bytes[2] == b'Z' || bytes[2] == b'z') {
        "ugc_zone"
    } else {
        "ugc_county"
    }
}

pub fn mapping_matches(mapping: &AreaMappingRow, alert: &ParsedCapAlert) -> bool {
    if mapping.area_type == "any" {
        return true;
    }
    let wanted = mapping
        .area_value
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    for area in &alert.areas {
        match mapping.area_type.as_str() {
            "ugc_zone" | "ugc_county" => {
                if area.ugc.iter().any(|code| {
                    code.eq_ignore_ascii_case(&wanted) && ugc_kind(code) == mapping.area_type
                }) {
                    return true;
                }
            }
            "same" => {
                if area
                    .same
                    .iter()
                    .any(|code| code.eq_ignore_ascii_case(&wanted))
                {
                    return true;
                }
            }
            "fips" => {
                if area
                    .fips
                    .iter()
                    .chain(area.same.iter())
                    .any(|code| code.eq_ignore_ascii_case(&wanted))
                {
                    return true;
                }
            }
            "polygon" => {
                let (point, polygon) =
                    parse_mapping_geometry(mapping.area_value.as_deref().unwrap_or(""));
                for cap_poly in &area.polygons {
                    if let Some((lat, lon)) = point {
                        if point_in_polygon(lat, lon, cap_poly) {
                            return true;
                        }
                    }
                    if let Some(ref ring) = polygon {
                        if polygons_intersect(ring, cap_poly) {
                            return true;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn status_allowed(feed: &CapFeedRow, status: &str) -> bool {
    match status.trim().to_ascii_lowercase().as_str() {
        "actual" => true,
        "test" | "exercise" => feed.allow_test,
        _ => false,
    }
}

fn event_allowed(feed: &CapFeedRow, event: &str) -> bool {
    match parse_json_list(feed.allowed_event_types.as_deref()) {
        Some(list) if !list.is_empty() => list.iter().any(|item| item.eq_ignore_ascii_case(event)),
        _ => true,
    }
}

fn severity_allowed(feed: &CapFeedRow, severity: &str) -> bool {
    severity_rank(severity) >= severity_rank(&feed.min_severity)
}

fn identifiers_for(alert: &ParsedCapAlert) -> Vec<String> {
    let mut ids = vec![alert.identifier.clone()];
    ids.extend(alert.references.iter().cloned());
    ids
}

fn alert_message(alert: &ParsedCapAlert) -> String {
    let mut parts = Vec::new();
    if !alert.headline.trim().is_empty() {
        parts.push(alert.headline.trim().to_string());
    }
    if !alert.instruction.trim().is_empty() {
        parts.push(alert.instruction.trim().to_string());
    } else if !alert.description.trim().is_empty() {
        parts.push(alert.description.trim().chars().take(1500).collect());
    }
    if parts.is_empty() {
        alert.event.clone()
    } else {
        parts.join("\n\n")
    }
}

fn normalize_expires(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    parse_timestamp_utc(raw)
        .ok()
        .map(|value| value.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

fn payload_hash(body: &[u8]) -> String {
    let digest = Sha256::digest(body);
    hex_encode(&digest)
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn audit_cap(
    repository: &ClientRepository,
    actor: Option<&str>,
    role: Option<&str>,
    event: &str,
    target: &str,
    detail: Value,
) {
    let _ = repository
        .record_audit_event(
            actor,
            role,
            event,
            Some(target),
            "ok",
            Some(&detail.to_string()),
            &Utc::now().to_rfc3339(),
        )
        .await;
}

fn feed_from_row(row: &tokio_postgres::Row) -> Result<CapFeedRow, String> {
    Ok(CapFeedRow {
        id: row.try_get(0).map_err(|e| e.to_string())?,
        name: row.try_get(1).map_err(|e| e.to_string())?,
        kind: row.try_get(2).map_err(|e| e.to_string())?,
        url: row.try_get(3).map_err(|e| e.to_string())?,
        nws_zones: row.try_get(4).map_err(|e| e.to_string())?,
        nws_counties: row.try_get(5).map_err(|e| e.to_string())?,
        nws_same: row.try_get(6).map_err(|e| e.to_string())?,
        nws_fips: row.try_get(7).map_err(|e| e.to_string())?,
        nws_area: row.try_get(8).map_err(|e| e.to_string())?,
        nws_point: row.try_get(9).map_err(|e| e.to_string())?,
        enabled: row.try_get(10).map_err(|e| e.to_string())?,
        poll_interval_seconds: row.try_get(11).map_err(|e| e.to_string())?,
        min_severity: row.try_get(12).map_err(|e| e.to_string())?,
        allowed_event_types: row.try_get(13).map_err(|e| e.to_string())?,
        event_template_mapping: row.try_get(14).map_err(|e| e.to_string())?,
        default_priority: row.try_get(15).map_err(|e| e.to_string())?,
        auto_clear: row.try_get(16).map_err(|e| e.to_string())?,
        allow_test: row.try_get(17).map_err(|e| e.to_string())?,
        created_by: row.try_get(18).map_err(|e| e.to_string())?,
        created_at: row.try_get(19).map_err(|e| e.to_string())?,
        last_polled_at: row.try_get(20).map_err(|e| e.to_string())?,
        last_status: row.try_get(21).map_err(|e| e.to_string())?,
        last_error: row.try_get(22).map_err(|e| e.to_string())?,
        etag: row.try_get(23).map_err(|e| e.to_string())?,
        last_modified: row.try_get(24).map_err(|e| e.to_string())?,
        consecutive_failures: row.try_get(25).map_err(|e| e.to_string())?,
        backoff_until: row.try_get(26).map_err(|e| e.to_string())?,
    })
}

const FEED_SELECT: &str = "SELECT id, name, kind, url, nws_zones, nws_counties, nws_same, nws_fips, nws_area, nws_point, enabled, poll_interval_seconds, min_severity, allowed_event_types, event_template_mapping, default_priority, auto_clear, allow_test, created_by, created_at, last_polled_at, last_status, last_error, etag, last_modified, consecutive_failures, backoff_until FROM emergency_cap_feeds";

pub async fn load_feeds(repository: &ClientRepository) -> Result<Vec<CapFeedRow>, String> {
    let rows = store(repository)
        .db()
        .await?
        .query(&format!("{FEED_SELECT} ORDER BY name, id"), &[])
        .await
        .map_err(|error| format!("list cap feeds: {error}"))?;
    rows.iter().map(feed_from_row).collect()
}

async fn load_feed(repository: &ClientRepository, id: &str) -> Result<Option<CapFeedRow>, String> {
    let row = store(repository)
        .db()
        .await?
        .query_opt(&format!("{FEED_SELECT} WHERE id=$1"), &[&id])
        .await
        .map_err(|error| format!("get cap feed: {error}"))?;
    row.as_ref().map(feed_from_row).transpose()
}

pub async fn load_mappings(
    repository: &ClientRepository,
    feed_id: &str,
) -> Result<Vec<AreaMappingRow>, String> {
    let rows = store(repository)
        .db()
        .await?
        .query(
            "SELECT id, feed_id, area_type, area_value, target_scope, target_value FROM emergency_cap_area_mappings WHERE feed_id=$1 ORDER BY id",
            &[&feed_id],
        )
        .await
        .map_err(|error| format!("list cap mappings: {error}"))?;
    rows.into_iter()
        .map(|row| {
            Ok(AreaMappingRow {
                id: row.try_get(0).map_err(|e| e.to_string())?,
                feed_id: row.try_get(1).map_err(|e| e.to_string())?,
                area_type: row.try_get(2).map_err(|e| e.to_string())?,
                area_value: row.try_get(3).map_err(|e| e.to_string())?,
                target_scope: row.try_get(4).map_err(|e| e.to_string())?,
                target_value: row.try_get(5).map_err(|e| e.to_string())?,
            })
        })
        .collect()
}

fn mapping_json(row: &AreaMappingRow) -> Value {
    json!({
        "id": row.id,
        "feed_id": row.feed_id,
        "area_type": row.area_type,
        "area_value": row.area_value,
        "target_scope": row.target_scope,
        "target_value": row.target_value,
    })
}

fn feed_json(feed: &CapFeedRow, mappings: &[AreaMappingRow]) -> Value {
    json!({
        "id": feed.id,
        "name": feed.name,
        "kind": feed.kind,
        "url": feed.url,
        "nws_zones": split_codes(feed.nws_zones.as_deref()),
        "nws_counties": split_codes(feed.nws_counties.as_deref()),
        "nws_same": split_codes(feed.nws_same.as_deref()),
        "nws_fips": split_codes(feed.nws_fips.as_deref()),
        "nws_area": feed.nws_area,
        "nws_point": feed.nws_point,
        "enabled": feed.enabled,
        "poll_interval_seconds": feed.poll_interval_seconds,
        "min_severity": feed.min_severity,
        "allowed_event_types": parse_json_list(feed.allowed_event_types.as_deref()),
        "event_template_mapping": parse_json_map(feed.event_template_mapping.as_deref()),
        "default_priority": feed.default_priority,
        "auto_clear": feed.auto_clear,
        "allow_test": feed.allow_test,
        "created_by": feed.created_by,
        "created_at": feed.created_at,
        "last_polled_at": feed.last_polled_at,
        "last_status": feed.last_status,
        "last_error": feed.last_error,
        "etag": feed.etag,
        "last_modified": feed.last_modified,
        "consecutive_failures": feed.consecutive_failures,
        "backoff_until": feed.backoff_until,
        "mappings": mappings.iter().map(mapping_json).collect::<Vec<_>>(),
        "resolved_url": feed_url(feed).ok(),
    })
}

async fn replace_mappings(
    repository: &ClientRepository,
    feed_id: &str,
    mappings: &[AreaMappingInput],
) -> Result<(), (StatusCode, String)> {
    let db = store(repository).db().await.map_err(|_| internal())?;
    db.execute(
        "DELETE FROM emergency_cap_area_mappings WHERE feed_id=$1",
        &[&feed_id],
    )
    .await
    .map_err(|_| internal())?;
    for mapping in mappings {
        let area_type = mapping
            .area_type
            .as_deref()
            .unwrap_or("any")
            .trim()
            .to_ascii_lowercase();
        if !["ugc_zone", "ugc_county", "same", "fips", "polygon", "any"]
            .contains(&area_type.as_str())
        {
            return Err(http_error(StatusCode::BAD_REQUEST, "invalid area_type"));
        }
        let target_scope = mapping
            .target_scope
            .as_deref()
            .unwrap_or(SCOPE_ALL)
            .trim()
            .to_ascii_lowercase();
        if ![SCOPE_ALL, SCOPE_CLIENTS, SCOPE_SITE, SCOPE_BUILDING].contains(&target_scope.as_str())
        {
            return Err(http_error(
                StatusCode::BAD_REQUEST,
                "invalid mapping target_scope",
            ));
        }
        let id = format!("capmap-{}", Uuid::new_v4().simple());
        db.execute(
            "INSERT INTO emergency_cap_area_mappings (id, feed_id, area_type, area_value, target_scope, target_value) VALUES ($1,$2,$3,$4,$5,$6)",
            &[
                &id,
                &feed_id,
                &area_type,
                &mapping.area_value,
                &target_scope,
                &mapping.target_value,
            ],
        )
        .await
        .map_err(|_| internal())?;
    }
    Ok(())
}

fn normalize_write(
    payload: &FeedWriteRequest,
    existing: Option<&CapFeedRow>,
) -> Result<CapFeedRow, (StatusCode, String)> {
    let name = payload
        .name
        .as_deref()
        .or_else(|| existing.map(|feed| feed.name.as_str()))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| http_error(StatusCode::BAD_REQUEST, "name is required"))?;
    if name.len() > 80 {
        return Err(http_error(StatusCode::BAD_REQUEST, "name is too long"));
    }
    let kind = payload
        .kind
        .as_deref()
        .or_else(|| existing.map(|feed| feed.kind.as_str()))
        .unwrap_or(KIND_NWS)
        .trim()
        .to_ascii_lowercase();
    if kind != KIND_NWS && kind != KIND_CAP_URL {
        return Err(http_error(
            StatusCode::BAD_REQUEST,
            "kind must be nws or cap_url",
        ));
    }
    let poll = payload
        .poll_interval_seconds
        .or_else(|| existing.map(|feed| feed.poll_interval_seconds))
        .unwrap_or(DEFAULT_POLL_SECONDS);
    if poll < MIN_POLL_SECONDS {
        return Err(http_error(
            StatusCode::BAD_REQUEST,
            "poll_interval_seconds must be at least 30",
        ));
    }
    let url = payload
        .url
        .clone()
        .or_else(|| existing.and_then(|feed| feed.url.clone()))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if let Some(ref url) = url {
        validate_http_url(url)?;
    }
    let feed = CapFeedRow {
        id: existing
            .map(|feed| feed.id.clone())
            .unwrap_or_else(|| format!("cap-{}", Uuid::new_v4().simple())),
        name: name.to_string(),
        kind,
        url,
        nws_zones: encode_codes(payload.nws_zones.as_ref())
            .or_else(|| existing.and_then(|feed| feed.nws_zones.clone())),
        nws_counties: encode_codes(payload.nws_counties.as_ref())
            .or_else(|| existing.and_then(|feed| feed.nws_counties.clone())),
        nws_same: encode_codes(payload.nws_same.as_ref())
            .or_else(|| existing.and_then(|feed| feed.nws_same.clone())),
        nws_fips: encode_codes(payload.nws_fips.as_ref())
            .or_else(|| existing.and_then(|feed| feed.nws_fips.clone())),
        nws_area: payload
            .nws_area
            .clone()
            .or_else(|| existing.and_then(|feed| feed.nws_area.clone())),
        nws_point: payload
            .nws_point
            .clone()
            .or_else(|| existing.and_then(|feed| feed.nws_point.clone())),
        enabled: payload
            .enabled
            .or_else(|| existing.map(|feed| feed.enabled))
            .unwrap_or(true),
        poll_interval_seconds: poll,
        min_severity: payload
            .min_severity
            .clone()
            .or_else(|| existing.map(|feed| feed.min_severity.clone()))
            .unwrap_or_else(|| "Minor".into()),
        allowed_event_types: payload
            .allowed_event_types
            .as_ref()
            .map(|value| value.to_string())
            .or_else(|| existing.and_then(|feed| feed.allowed_event_types.clone())),
        event_template_mapping: payload
            .event_template_mapping
            .as_ref()
            .map(|value| value.to_string())
            .or_else(|| existing.and_then(|feed| feed.event_template_mapping.clone())),
        default_priority: payload
            .default_priority
            .or_else(|| existing.map(|feed| feed.default_priority))
            .unwrap_or(70)
            .clamp(0, 1000),
        auto_clear: payload
            .auto_clear
            .or_else(|| existing.map(|feed| feed.auto_clear))
            .unwrap_or(true),
        allow_test: payload
            .allow_test
            .or_else(|| existing.map(|feed| feed.allow_test))
            .unwrap_or(false),
        created_by: existing.and_then(|feed| feed.created_by.clone()),
        created_at: existing
            .map(|feed| feed.created_at.clone())
            .unwrap_or_else(|| Utc::now().to_rfc3339()),
        last_polled_at: existing.and_then(|feed| feed.last_polled_at.clone()),
        last_status: existing.and_then(|feed| feed.last_status.clone()),
        last_error: existing.and_then(|feed| feed.last_error.clone()),
        etag: existing.and_then(|feed| feed.etag.clone()),
        last_modified: existing.and_then(|feed| feed.last_modified.clone()),
        consecutive_failures: existing.map(|feed| feed.consecutive_failures).unwrap_or(0),
        backoff_until: existing.and_then(|feed| feed.backoff_until.clone()),
    };
    feed_url(&feed).map_err(|error| http_error(StatusCode::BAD_REQUEST, error))?;
    Ok(feed)
}

async fn persist_feed_status(
    repository: &ClientRepository,
    feed: &CapFeedRow,
) -> Result<(), String> {
    store(repository)
        .db()
        .await?
        .execute(
            "UPDATE emergency_cap_feeds SET last_polled_at=$1, last_status=$2, last_error=$3, etag=$4, last_modified=$5, consecutive_failures=$6, backoff_until=$7 WHERE id=$8",
            &[
                &feed.last_polled_at,
                &feed.last_status,
                &feed.last_error,
                &feed.etag,
                &feed.last_modified,
                &feed.consecutive_failures,
                &feed.backoff_until,
                &feed.id,
            ],
        )
        .await
        .map_err(|error| format!("update cap feed status: {error}"))?;
    Ok(())
}

fn backoff_seconds(failures: i32, interval: i32) -> i64 {
    let shift = failures.clamp(1, 6) as u32;
    let delay = (interval as i64).saturating_mul(1i64 << shift);
    delay.min(15 * 60)
}

fn feed_due(feed: &CapFeedRow, now: chrono::DateTime<Utc>) -> bool {
    if let Some(until) = feed.backoff_until.as_deref() {
        if let Ok(parsed) = parse_timestamp_utc(until) {
            if parsed > now {
                return false;
            }
        }
    }
    match feed
        .last_polled_at
        .as_deref()
        .and_then(|value| parse_timestamp_utc(value).ok())
    {
        Some(last) => {
            now.signed_duration_since(last).num_seconds() >= i64::from(feed.poll_interval_seconds)
        }
        None => true,
    }
}

async fn resolve_mapping_targets(
    repository: &ClientRepository,
    mappings: &[AreaMappingRow],
    alert: &ParsedCapAlert,
) -> Result<Option<(String, Vec<String>, Option<String>)>, (StatusCode, String)> {
    let matched: Vec<&AreaMappingRow> = mappings
        .iter()
        .filter(|mapping| mapping_matches(mapping, alert))
        .collect();
    if matched.is_empty() {
        return Ok(None);
    }
    if matched
        .iter()
        .any(|mapping| mapping.target_scope == SCOPE_ALL)
    {
        return Ok(Some((SCOPE_ALL.to_string(), Vec::new(), None)));
    }
    let mut ids = HashSet::new();
    let mut stored = Vec::new();
    for mapping in matched {
        stored.push(format!(
            "{}:{}",
            mapping.target_scope,
            mapping.target_value.clone().unwrap_or_default()
        ));
        match mapping.target_scope.as_str() {
            SCOPE_CLIENTS => {
                if let Some(raw) = mapping.target_value.as_deref() {
                    for id in raw.split(',') {
                        let trimmed = id.trim();
                        if !trimmed.is_empty() {
                            ids.insert(trimmed.to_string());
                        }
                    }
                }
            }
            SCOPE_SITE | SCOPE_BUILDING => {
                if let Some(value) = mapping.target_value.as_deref() {
                    for id in clients_for_tag(repository, &mapping.target_scope, value).await? {
                        ids.insert(id);
                    }
                }
            }
            _ => {}
        }
    }
    if ids.is_empty() {
        return Ok(None);
    }
    let mut client_ids: Vec<String> = ids.into_iter().collect();
    client_ids.sort();
    Ok(Some((
        SCOPE_CLIENTS.to_string(),
        client_ids,
        Some(stored.join(",")),
    )))
}

fn build_spec(
    feed: &CapFeedRow,
    alert: &ParsedCapAlert,
    target_scope: String,
    client_ids: Vec<String>,
    target_value: Option<String>,
) -> CreateAlertSpec {
    let template = template_for_event(feed, &alert.event);
    let title = if alert.headline.trim().is_empty() {
        if alert.event.trim().is_empty() {
            template.title.clone()
        } else {
            alert.event.clone()
        }
    } else {
        alert.headline.chars().take(200).collect()
    };
    CreateAlertSpec {
        title,
        message: alert_message(alert),
        severity: map_cap_severity(&alert.severity).to_string(),
        template: Some(template),
        layout_id: None,
        target_scope,
        client_ids,
        display_index: None,
        expires_at: normalize_expires(alert.expires.as_deref()),
        priority: feed.default_priority,
        source: SOURCE_CAP.to_string(),
        triggered_by: feed.name.clone(),
        external_id: Some(alert.identifier.clone()),
        webhook_id: None,
        cap_feed_id: Some(feed.id.clone()),
        target_value,
    }
}

#[derive(Debug, Default)]
pub struct ApplyStats {
    pub created: usize,
    pub updated: usize,
    pub cleared: usize,
    pub skipped: usize,
}

pub async fn apply_parsed_alerts(
    repository: &ClientRepository,
    feed: &CapFeedRow,
    alerts: &[ParsedCapAlert],
    dry_run: bool,
) -> Result<(ApplyStats, Vec<Value>), (StatusCode, String)> {
    let mappings = load_mappings(repository, &feed.id)
        .await
        .map_err(|_| internal())?;
    let mut stats = ApplyStats::default();
    let mut preview = Vec::new();
    let mut seen_active = HashSet::new();
    for alert in alerts {
        if !status_allowed(feed, &alert.status) {
            stats.skipped += 1;
            continue;
        }
        let msg = alert.msg_type.trim().to_ascii_lowercase();
        if msg == "cancel" {
            if feed.auto_clear && !dry_run {
                if let Some(existing) =
                    find_active_cap_alert(repository, &feed.id, &identifiers_for(alert)).await?
                {
                    let cleared = clear_alert_record(repository, &existing.id, &feed.name).await?;
                    stats.cleared += 1;
                    audit_cap(
                        repository,
                        Some(&feed.name),
                        Some("system"),
                        "emergency.cap.clear",
                        &cleared.id,
                        json!({"feed": feed.name, "identifier": alert.identifier, "reason": "cancel"}),
                    )
                    .await;
                }
            }
            preview.push(json!({
                "identifier": alert.identifier,
                "msg_type": alert.msg_type,
                "event": alert.event,
                "action": "cancel",
            }));
            continue;
        }
        if !severity_allowed(feed, &alert.severity) || !event_allowed(feed, &alert.event) {
            stats.skipped += 1;
            continue;
        }
        let Some((scope, client_ids, target_value)) =
            resolve_mapping_targets(repository, &mappings, alert).await?
        else {
            stats.skipped += 1;
            preview.push(json!({
                "identifier": alert.identifier,
                "event": alert.event,
                "severity": alert.severity,
                "matched": false,
            }));
            continue;
        };
        seen_active.insert(alert.identifier.clone());
        for reference in &alert.references {
            seen_active.insert(reference.clone());
        }
        let spec = build_spec(
            feed,
            alert,
            scope.clone(),
            client_ids.clone(),
            target_value.clone(),
        );
        preview.push(json!({
            "identifier": alert.identifier,
            "msg_type": alert.msg_type,
            "event": alert.event,
            "severity": alert.severity,
            "headline": alert.headline,
            "expires": alert.expires,
            "matched": true,
            "target_scope": scope,
            "client_ids": client_ids,
            "template": spec.template.as_ref().map(|item| item.id.clone()),
            "title": spec.title,
            "message": spec.message,
        }));
        if dry_run {
            continue;
        }
        if msg == "update" {
            if let Some(existing) =
                find_active_cap_alert(repository, &feed.id, &identifiers_for(alert)).await?
            {
                let updated = update_alert_record(repository, &existing.id, &spec).await?;
                stats.updated += 1;
                audit_cap(
                    repository,
                    Some(&feed.name),
                    Some("system"),
                    "emergency.cap.update",
                    &updated.id,
                    json!({"feed": feed.name, "identifier": alert.identifier, "version": updated.version}),
                )
                .await;
                continue;
            }
        }
        if let Some(existing) =
            find_alert_by_cap_external_id(repository, &feed.id, &alert.identifier).await?
        {
            if existing.cleared_at.is_none() {
                stats.skipped += 1;
                continue;
            }
        }
        let created = create_alert_record(repository, spec).await?;
        stats.created += 1;
        audit_cap(
            repository,
            Some(&feed.name),
            Some("system"),
            "emergency.cap.trigger",
            &created.id,
            json!({"feed": feed.name, "identifier": alert.identifier, "event": alert.event}),
        )
        .await;
    }
    if feed.auto_clear && !dry_run {
        stats.cleared += auto_clear_missing(repository, feed, &seen_active).await?;
    }
    Ok((stats, preview))
}

async fn auto_clear_missing(
    repository: &ClientRepository,
    feed: &CapFeedRow,
    seen_active: &HashSet<String>,
) -> Result<usize, (StatusCode, String)> {
    let now = Utc::now().to_rfc3339();
    let alerts = load_alert_rows(repository).await.map_err(|_| internal())?;
    let mut cleared = 0;
    for alert in alerts {
        if alert.cap_feed_id.as_deref() != Some(feed.id.as_str()) {
            continue;
        }
        if alert.cleared_at.is_some() {
            continue;
        }
        let expired = alert.expires_at.as_deref().is_some_and(|expires| {
            parse_timestamp_utc(expires)
                .ok()
                .zip(parse_timestamp_utc(&now).ok())
                .is_some_and(|(exp, now_ts)| exp <= now_ts)
        });
        let missing = emergency::alert_is_active(&alert, &now)
            && alert
                .external_id
                .as_deref()
                .is_some_and(|id| !seen_active.contains(id));
        if expired || missing {
            let _ = clear_alert_record(repository, &alert.id, &feed.name).await?;
            cleared += 1;
            audit_cap(
                repository,
                Some(&feed.name),
                Some("system"),
                "emergency.cap.clear",
                &alert.id,
                json!({
                    "feed": feed.name,
                    "identifier": alert.external_id,
                    "reason": if expired { "expiry" } else { "dropped" },
                }),
            )
            .await;
        }
    }
    Ok(cleared)
}

async fn auto_clear_expired(
    repository: &ClientRepository,
    feed: &CapFeedRow,
) -> Result<usize, (StatusCode, String)> {
    let now = Utc::now().to_rfc3339();
    let alerts = load_alert_rows(repository).await.map_err(|_| internal())?;
    let mut cleared = 0;
    for alert in alerts {
        if alert.cap_feed_id.as_deref() != Some(feed.id.as_str()) {
            continue;
        }
        if alert.cleared_at.is_some() {
            continue;
        }
        let expired = alert.expires_at.as_deref().is_some_and(|expires| {
            parse_timestamp_utc(expires)
                .ok()
                .zip(parse_timestamp_utc(&now).ok())
                .is_some_and(|(exp, now_ts)| exp <= now_ts)
        });
        if expired {
            let _ = clear_alert_record(repository, &alert.id, &feed.name).await?;
            cleared += 1;
        }
    }
    Ok(cleared)
}

pub async fn poll_feed(
    repository: &ClientRepository,
    feed: &mut CapFeedRow,
    dry_run: bool,
) -> Result<Value, String> {
    let url = feed_url(feed)?;
    let user_agent = configured_user_agent(repository).await;
    let accept = if feed.kind == KIND_NWS {
        "application/geo+json, application/cap+xml, application/atom+xml"
    } else {
        "application/cap+xml, application/atom+xml, application/xml, text/xml"
    };
    let request = FetchRequest {
        url: url.clone(),
        etag: if dry_run { None } else { feed.etag.clone() },
        last_modified: if dry_run {
            None
        } else {
            feed.last_modified.clone()
        },
        user_agent,
        accept: accept.to_string(),
    };
    let response = current_fetcher().fetch(request).await?;
    let now = Utc::now();
    feed.last_polled_at = Some(now.to_rfc3339());
    if response.status == 304 {
        feed.last_status = Some("not_modified".into());
        feed.last_error = None;
        feed.consecutive_failures = 0;
        feed.backoff_until = None;
        if !dry_run {
            persist_feed_status(repository, feed).await?;
            if feed.auto_clear {
                let _ = auto_clear_expired(repository, feed).await;
            }
        }
        return Ok(json!({
            "status": "not_modified",
            "url": url,
            "alerts": [],
        }));
    }
    if !(200..300).contains(&response.status) {
        return Err(format!("feed HTTP {}", response.status));
    }
    let parsed = parse_feed_body(&response.body)?;
    let (stats, preview) = apply_parsed_alerts(repository, feed, &parsed, dry_run)
        .await
        .map_err(|(_, message)| message)?;
    feed.last_status = Some("ok".into());
    feed.last_error = None;
    feed.consecutive_failures = 0;
    feed.backoff_until = None;
    if !dry_run {
        feed.etag = response.etag.clone();
        feed.last_modified = response.last_modified.clone();
        persist_feed_status(repository, feed).await?;
        audit_cap(
            repository,
            Some(&feed.name),
            Some("system"),
            "emergency.cap.poll",
            &feed.id,
            json!({
                "status": response.status,
                "bytes": response.body.len(),
                "sha256": payload_hash(&response.body),
                "created": stats.created,
                "updated": stats.updated,
                "cleared": stats.cleared,
            }),
        )
        .await;
    }
    Ok(json!({
        "status": "ok",
        "url": url,
        "created": stats.created,
        "updated": stats.updated,
        "cleared": stats.cleared,
        "skipped": stats.skipped,
        "alerts": preview,
        "sha256": payload_hash(&response.body),
    }))
}

async fn mark_feed_error(repository: &ClientRepository, feed: &mut CapFeedRow, error: &str) {
    feed.last_polled_at = Some(Utc::now().to_rfc3339());
    feed.last_status = Some("error".into());
    feed.last_error = Some(error.chars().take(500).collect());
    feed.consecutive_failures = feed.consecutive_failures.saturating_add(1);
    let delay = backoff_seconds(feed.consecutive_failures, feed.poll_interval_seconds);
    feed.backoff_until = Some((Utc::now() + ChronoDuration::seconds(delay)).to_rfc3339());
    let _ = persist_feed_status(repository, feed).await;
}

pub async fn poll_due_feeds(repository: &ClientRepository) -> Result<usize, String> {
    let mut feeds = load_feeds(repository).await?;
    let now = Utc::now();
    let mut polled = 0;
    for feed in feeds.iter_mut() {
        if !feed.enabled || !feed_due(feed, now) {
            continue;
        }
        match poll_feed(repository, feed, false).await {
            Ok(_) => polled += 1,
            Err(error) => {
                log::warn!("CAP feed {} poll failed: {error}", feed.name);
                mark_feed_error(repository, feed, &error).await;
            }
        }
    }
    Ok(polled)
}

async fn remember_lock_holder(repository: &ClientRepository, holder: Option<&str>) {
    *lock_holder_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = holder.map(ToOwned::to_owned);
    let payload = json!({
        "node": holder,
        "updated_at": Utc::now().to_rfc3339(),
    });
    let _ = store(repository)
        .put_server_runtime_state(
            LOCK_HOLDER_KEY,
            &payload.to_string(),
            &Utc::now().to_rfc3339(),
        )
        .await;
}

#[cfg(test)]
pub async fn poll_once_with_lock(repository: &ClientRepository) -> Option<usize> {
    crate::advisory_lock::try_with_job_lock_for_repo(
        repository,
        crate::advisory_lock::JOB_EMERGENCY_CAP,
        || async {
            remember_lock_holder(repository, Some(&node_id())).await;
            poll_due_feeds(repository).await.unwrap_or(0)
        },
    )
    .await
}

pub fn spawn_poller(repository: ClientRepository) {
    tokio::spawn(async move {
        loop {
            match crate::advisory_lock::try_acquire(
                repository.database_url(),
                crate::advisory_lock::JOB_EMERGENCY_CAP,
            )
            .await
            {
                Ok(Some(lock)) => {
                    remember_lock_holder(&repository, Some(&node_id())).await;
                    loop {
                        if crate::maintenance::is_read_only() {
                            tokio::time::sleep(Duration::from_secs(5)).await;
                            continue;
                        }
                        if let Err(error) = poll_due_feeds(&repository).await {
                            log::warn!("CAP poller tick failed: {error}");
                        }
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        // The dedicated lock session stays open for this loop.
                        let _ = &lock;
                    }
                }
                Ok(None) => {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
                Err(error) => {
                    log::warn!("CAP poller could not take advisory lock: {error}");
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            }
        }
    });
}

async fn lock_holder_status(repository: &ClientRepository) -> Value {
    let local = lock_holder_slot()
        .lock()
        .ok()
        .and_then(|guard| guard.clone());
    let stored = store(repository)
        .get_server_runtime_state(LOCK_HOLDER_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|(json, _)| serde_json::from_str::<Value>(&json).ok());
    json!({
        "this_node": node_id(),
        "this_node_holds_lock": local.is_some(),
        "lock_holder": stored
            .as_ref()
            .and_then(|value| value.get("node").cloned())
            .unwrap_or(Value::Null),
        "lock_key": crate::advisory_lock::job_lock_key(crate::advisory_lock::JOB_EMERGENCY_CAP),
    })
}

pub async fn list_feeds(
    State(repository): State<ClientRepository>,
    Extension(_principal): Extension<AuthenticatedPrincipal>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let feeds = load_feeds(&repository).await.map_err(|_| internal())?;
    let mut out = Vec::new();
    for feed in feeds {
        let mappings = load_mappings(&repository, &feed.id)
            .await
            .map_err(|_| internal())?;
        out.push(feed_json(&feed, &mappings));
    }
    Ok(AxumJson(json!({
        "feeds": out,
        "user_agent": configured_user_agent(&repository).await,
        "lock": lock_holder_status(&repository).await,
    })))
}

pub async fn get_feed(
    State(repository): State<ClientRepository>,
    Extension(_principal): Extension<AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let feed = load_feed(&repository, &id)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| http_error(StatusCode::NOT_FOUND, "feed not found"))?;
    let mappings = load_mappings(&repository, &feed.id)
        .await
        .map_err(|_| internal())?;
    Ok(AxumJson(feed_json(&feed, &mappings)))
}

pub async fn create_feed(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<AuthenticatedPrincipal>,
    axum::Json(payload): axum::Json<FeedWriteRequest>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    admin_only(&principal)?;
    let mut feed = normalize_write(&payload, None)?;
    feed.created_by = Some(principal.username.clone());
    let db = store(&repository).db().await.map_err(|_| internal())?;
    db.execute(
        "INSERT INTO emergency_cap_feeds (id, name, kind, url, nws_zones, nws_counties, nws_same, nws_fips, nws_area, nws_point, enabled, poll_interval_seconds, min_severity, allowed_event_types, event_template_mapping, default_priority, auto_clear, allow_test, created_by, created_at, last_polled_at, last_status, last_error, etag, last_modified, consecutive_failures, backoff_until) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,NULL,NULL,NULL,NULL,NULL,0,NULL)",
        &[
            &feed.id, &feed.name, &feed.kind, &feed.url, &feed.nws_zones, &feed.nws_counties,
            &feed.nws_same, &feed.nws_fips, &feed.nws_area, &feed.nws_point, &feed.enabled,
            &feed.poll_interval_seconds, &feed.min_severity, &feed.allowed_event_types,
            &feed.event_template_mapping, &feed.default_priority, &feed.auto_clear, &feed.allow_test,
            &feed.created_by, &feed.created_at,
        ],
    )
    .await
    .map_err(|error| {
        if error.code().is_some_and(|code| code.code() == "23505") {
            http_error(StatusCode::CONFLICT, "feed name already exists")
        } else {
            internal()
        }
    })?;
    if let Some(mappings) = payload.mappings.as_ref() {
        replace_mappings(&repository, &feed.id, mappings).await?;
    }
    audit_cap(
        &repository,
        Some(&principal.username),
        Some(&principal.role),
        "emergency.cap.feed.create",
        &feed.id,
        json!({"name": feed.name, "kind": feed.kind}),
    )
    .await;
    let mappings = load_mappings(&repository, &feed.id)
        .await
        .map_err(|_| internal())?;
    Ok(AxumJson(feed_json(&feed, &mappings)))
}

pub async fn patch_feed(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<AuthenticatedPrincipal>,
    Path(id): Path<String>,
    axum::Json(payload): axum::Json<FeedWriteRequest>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    admin_only(&principal)?;
    let existing = load_feed(&repository, &id)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| http_error(StatusCode::NOT_FOUND, "feed not found"))?;
    let feed = normalize_write(&payload, Some(&existing))?;
    let db = store(&repository).db().await.map_err(|_| internal())?;
    db.execute(
        "UPDATE emergency_cap_feeds SET name=$1, kind=$2, url=$3, nws_zones=$4, nws_counties=$5, nws_same=$6, nws_fips=$7, nws_area=$8, nws_point=$9, enabled=$10, poll_interval_seconds=$11, min_severity=$12, allowed_event_types=$13, event_template_mapping=$14, default_priority=$15, auto_clear=$16, allow_test=$17 WHERE id=$18",
        &[
            &feed.name, &feed.kind, &feed.url, &feed.nws_zones, &feed.nws_counties, &feed.nws_same,
            &feed.nws_fips, &feed.nws_area, &feed.nws_point, &feed.enabled, &feed.poll_interval_seconds,
            &feed.min_severity, &feed.allowed_event_types, &feed.event_template_mapping,
            &feed.default_priority, &feed.auto_clear, &feed.allow_test, &feed.id,
        ],
    )
    .await
    .map_err(|_| internal())?;
    if let Some(mappings) = payload.mappings.as_ref() {
        replace_mappings(&repository, &feed.id, mappings).await?;
    }
    audit_cap(
        &repository,
        Some(&principal.username),
        Some(&principal.role),
        "emergency.cap.feed.update",
        &feed.id,
        json!({"name": feed.name, "enabled": feed.enabled}),
    )
    .await;
    let mappings = load_mappings(&repository, &feed.id)
        .await
        .map_err(|_| internal())?;
    Ok(AxumJson(feed_json(&feed, &mappings)))
}

pub async fn delete_feed(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    admin_only(&principal)?;
    let db = store(&repository).db().await.map_err(|_| internal())?;
    let deleted = db
        .execute("DELETE FROM emergency_cap_feeds WHERE id=$1", &[&id])
        .await
        .map_err(|_| internal())?;
    if deleted == 0 {
        return Err(http_error(StatusCode::NOT_FOUND, "feed not found"));
    }
    audit_cap(
        &repository,
        Some(&principal.username),
        Some(&principal.role),
        "emergency.cap.feed.delete",
        &id,
        json!({}),
    )
    .await;
    Ok(AxumJson(json!({ "ok": true, "id": id })))
}

pub async fn test_fetch(
    State(repository): State<ClientRepository>,
    Extension(principal): Extension<AuthenticatedPrincipal>,
    Path(id): Path<String>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    admin_only(&principal)?;
    let mut feed = load_feed(&repository, &id)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| http_error(StatusCode::NOT_FOUND, "feed not found"))?;
    let before = load_alert_rows(&repository).await.map_err(|_| internal())?;
    let result = poll_feed(&repository, &mut feed, true)
        .await
        .map_err(|error| http_error(StatusCode::BAD_GATEWAY, error))?;
    let after = load_alert_rows(&repository).await.map_err(|_| internal())?;
    if after.len() != before.len() {
        return Err(internal());
    }
    audit_cap(
        &repository,
        Some(&principal.username),
        Some(&principal.role),
        "emergency.cap.feed.test",
        &id,
        json!({"sha256": result.get("sha256"), "matched": result.get("alerts").and_then(Value::as_array).map(|items| items.len())}),
    )
    .await;
    Ok(AxumJson(result))
}

pub async fn feed_status(
    State(repository): State<ClientRepository>,
    Extension(_principal): Extension<AuthenticatedPrincipal>,
) -> Result<AxumJson<Value>, (StatusCode, String)> {
    let feeds = load_feeds(&repository).await.map_err(|_| internal())?;
    Ok(AxumJson(json!({
        "lock": lock_holder_status(&repository).await,
        "user_agent": configured_user_agent(&repository).await,
        "feeds": feeds.iter().map(|feed| json!({
            "id": feed.id,
            "name": feed.name,
            "enabled": feed.enabled,
            "last_polled_at": feed.last_polled_at,
            "last_status": feed.last_status,
            "last_error": feed.last_error,
            "consecutive_failures": feed.consecutive_failures,
            "backoff_until": feed.backoff_until,
        })).collect::<Vec<_>>(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{register_client, ClientRegisterRequest, RuntimeState};
    use crate::emergency::winning_delivery_for;
    use axum::extract::State as AxumState;
    use axum::http::{HeaderMap, Uri};
    use axum::Json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static TEST_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    const CAP_ALERT: &str = include_str!("../tests/fixtures/cap/cap-alert.xml");
    const CAP_TEST: &str = include_str!("../tests/fixtures/cap/cap-test.xml");
    const CAP_UPDATE: &str = include_str!("../tests/fixtures/cap/cap-update.xml");
    const CAP_CANCEL: &str = include_str!("../tests/fixtures/cap/cap-cancel.xml");
    const CAP_MINOR: &str = include_str!("../tests/fixtures/cap/cap-minor.xml");
    const CAP_ATOM: &str = include_str!("../tests/fixtures/cap/atom-feed.xml");
    const NWS_GEOJSON: &str = include_str!("../tests/fixtures/cap/nws-tornado.geojson");

    /// Rewrite fixture timestamps from `Utc::now()` so CAP alerts stay active.
    fn live_cap_fixture(template: &str) -> String {
        let now = Utc::now();
        let stamp = |delta: ChronoDuration| {
            (now + delta).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        template
            .replace("__CAP_SENT__", &stamp(ChronoDuration::hours(-1)))
            .replace("__CAP_UPDATE_SENT__", &stamp(ChronoDuration::minutes(-30)))
            .replace("__CAP_CANCEL_SENT__", &stamp(ChronoDuration::zero()))
            .replace("__CAP_EXPIRES__", &stamp(ChronoDuration::hours(6)))
            .replace("__CAP_UPDATE_EXPIRES__", &stamp(ChronoDuration::hours(7)))
    }

    fn admin() -> AuthenticatedPrincipal {
        AuthenticatedPrincipal {
            username: "ada.admin".into(),
            role: "admin".into(),
        }
    }

    fn operator() -> AuthenticatedPrincipal {
        AuthenticatedPrincipal {
            username: "otto.op".into(),
            role: "operator".into(),
        }
    }

    fn viewer() -> AuthenticatedPrincipal {
        AuthenticatedPrincipal {
            username: "vic.view".into(),
            role: "viewer".into(),
        }
    }

    struct ScriptedFetcher {
        body: Vec<u8>,
        status: u16,
        etag: Option<String>,
        calls: AtomicUsize,
        last_if_none_match: Mutex<Option<String>>,
        last_user_agent: Mutex<Option<String>>,
    }

    impl ScriptedFetcher {
        fn new(body: impl AsRef<str>, status: u16) -> Arc<Self> {
            Arc::new(Self {
                body: body.as_ref().as_bytes().to_vec(),
                status,
                etag: Some("\"cap-etag-1\"".into()),
                calls: AtomicUsize::new(0),
                last_if_none_match: Mutex::new(None),
                last_user_agent: Mutex::new(None),
            })
        }
    }

    impl CapFetcher for ScriptedFetcher {
        fn fetch(&self, request: FetchRequest) -> FetchFuture {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_if_none_match.lock().unwrap() = request.etag.clone();
            *self.last_user_agent.lock().unwrap() = Some(request.user_agent.clone());
            let status = if request.etag.as_deref() == Some("\"cap-etag-1\"") && self.status == 200
            {
                // Conditional GET path is tested separately with status 304.
                self.status
            } else {
                self.status
            };
            let body = self.body.clone();
            let etag = self.etag.clone();
            Box::pin(async move {
                Ok(FetchResponse {
                    status,
                    body,
                    etag,
                    last_modified: Some("Sun, 28 Dec 2026 12:00:00 GMT".into()),
                })
            })
        }
    }

    struct StatusFetcher {
        status: u16,
        calls: AtomicUsize,
    }

    impl CapFetcher for StatusFetcher {
        fn fetch(&self, _request: FetchRequest) -> FetchFuture {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let status = self.status;
            Box::pin(async move {
                Ok(FetchResponse {
                    status,
                    body: b"nope".to_vec(),
                    etag: None,
                    last_modified: None,
                })
            })
        }
    }

    async fn register_tagged(
        repository: &ClientRepository,
        client_id: &str,
        site: Option<&str>,
        building: Option<&str>,
    ) {
        std::env::set_var("SIGNAGE_ALLOW_DEFAULT_PASSWORD", "1");
        let payload: ClientRegisterRequest = serde_json::from_value(json!({
            "client_id": client_id,
            "hostname": client_id,
            "client_agent": true,
            "client_auth_token": format!("{:0<32}", client_id),
            "emergency": true,
            "displays": [{"display_index": 0, "enabled": true, "connector": "HDMI-1"}],
        }))
        .unwrap();
        let state = RuntimeState::postgres(repository.postgres_store());
        let _ = register_client(
            AxumState(state),
            HeaderMap::new(),
            Uri::from_static("/api/clients/register"),
            Json(payload),
        )
        .await
        .unwrap();
        repository
            .set_client_site_tags(client_id, site, building)
            .await
            .unwrap();
    }

    async fn insert_feed(
        repository: &ClientRepository,
        name: &str,
        url: &str,
        mappings: Vec<AreaMappingInput>,
        min_severity: &str,
    ) -> String {
        let created = create_feed(
            State(repository.clone()),
            Extension(admin()),
            Json(FeedWriteRequest {
                name: Some(name.into()),
                kind: Some("cap_url".into()),
                url: Some(url.into()),
                nws_zones: None,
                nws_counties: None,
                nws_same: None,
                nws_fips: None,
                nws_area: None,
                nws_point: None,
                enabled: Some(true),
                poll_interval_seconds: Some(30),
                min_severity: Some(min_severity.into()),
                allowed_event_types: None,
                event_template_mapping: Some(json!({"Tornado Warning": "shelter_in_place"})),
                default_priority: Some(80),
                auto_clear: Some(true),
                allow_test: Some(false),
                mappings: Some(mappings),
            }),
        )
        .await
        .expect("create feed")
        .0;
        created["id"].as_str().unwrap().to_string()
    }

    fn county_mapping() -> AreaMappingInput {
        AreaMappingInput {
            area_type: Some("ugc_county".into()),
            area_value: Some("OKC109".into()),
            target_scope: Some("all".into()),
            target_value: None,
        }
    }

    #[test]
    fn parse_cap_xml_geojson_and_atom() {
        let xml = parse_feed_body(live_cap_fixture(CAP_ALERT).as_bytes()).unwrap();
        assert_eq!(xml.len(), 1);
        assert_eq!(xml[0].identifier, "CAP-OK-TORNADO-1");
        assert_eq!(xml[0].status, "Actual");
        assert_eq!(xml[0].msg_type, "Alert");
        assert_eq!(xml[0].event, "Tornado Warning");
        assert_eq!(xml[0].severity, "Extreme");
        assert!(xml[0].areas[0].ugc.iter().any(|code| code == "OKC109"));
        assert!(xml[0].areas[0].same.iter().any(|code| code == "040109"));
        assert!(xml[0].areas[0].fips.iter().any(|code| code == "040109"));
        assert!(!xml[0].areas[0].polygons.is_empty());

        let geo = parse_feed_body(live_cap_fixture(NWS_GEOJSON).as_bytes()).unwrap();
        assert_eq!(geo[0].identifier, "urn:oid:2.49.0.1.840.0.nws-tornado-1");
        assert_eq!(geo[0].event, "Tornado Warning");
        assert!(geo[0].areas[0].ugc.iter().any(|code| code == "OKZ025"));

        let atom = parse_feed_body(live_cap_fixture(CAP_ATOM).as_bytes()).unwrap();
        assert_eq!(atom[0].identifier, "CAP-OK-TORNADO-1");
        assert_eq!(atom[0].headline, "Tornado Warning for Oklahoma County");
    }

    #[test]
    fn test_and_exercise_are_filtered_unless_allowed() {
        let parsed = parse_feed_body(live_cap_fixture(CAP_TEST).as_bytes()).unwrap();
        let feed = CapFeedRow {
            id: "f".into(),
            name: "n".into(),
            kind: KIND_CAP_URL.into(),
            url: Some("http://127.0.0.1/feed".into()),
            nws_zones: None,
            nws_counties: None,
            nws_same: None,
            nws_fips: None,
            nws_area: None,
            nws_point: None,
            enabled: true,
            poll_interval_seconds: 60,
            min_severity: "Minor".into(),
            allowed_event_types: None,
            event_template_mapping: None,
            default_priority: 70,
            auto_clear: true,
            allow_test: false,
            created_by: None,
            created_at: "2026-12-28T00:00:00Z".into(),
            last_polled_at: None,
            last_status: None,
            last_error: None,
            etag: None,
            last_modified: None,
            consecutive_failures: 0,
            backoff_until: None,
        };
        assert!(!status_allowed(&feed, &parsed[0].status));
        let mut allowed = feed.clone();
        allowed.allow_test = true;
        assert!(status_allowed(&allowed, "Exercise"));
        assert!(status_allowed(&allowed, "Test"));
    }

    #[test]
    fn min_severity_filters_minor_alerts() {
        assert!(severity_rank("Extreme") > severity_rank("Severe"));
        assert!(severity_rank("Minor") < severity_rank("Moderate"));
        let feed_min = "Severe";
        assert!(severity_rank("Extreme") >= severity_rank(feed_min));
        assert!(severity_rank("Minor") < severity_rank(feed_min));
        assert_eq!(map_cap_severity("Extreme"), "critical");
        assert_eq!(map_cap_severity("Moderate"), "warning");
    }

    #[test]
    fn area_mapping_matches_ugc_same_fips_and_polygon() {
        let alert = parse_feed_body(live_cap_fixture(CAP_ALERT).as_bytes())
            .unwrap()
            .remove(0);
        let ugc = AreaMappingRow {
            id: "1".into(),
            feed_id: "f".into(),
            area_type: "ugc_county".into(),
            area_value: Some("OKC109".into()),
            target_scope: "all".into(),
            target_value: None,
        };
        let zone = AreaMappingRow {
            area_type: "ugc_zone".into(),
            area_value: Some("OKZ025".into()),
            ..ugc.clone()
        };
        let same = AreaMappingRow {
            area_type: "same".into(),
            area_value: Some("040109".into()),
            ..ugc.clone()
        };
        let fips = AreaMappingRow {
            area_type: "fips".into(),
            area_value: Some("040109".into()),
            ..ugc.clone()
        };
        let polygon = AreaMappingRow {
            area_type: "polygon".into(),
            area_value: Some("35.5,-97.5".into()),
            ..ugc.clone()
        };
        let miss = AreaMappingRow {
            area_type: "ugc_county".into(),
            area_value: Some("TXC001".into()),
            ..ugc.clone()
        };
        assert!(mapping_matches(&ugc, &alert));
        assert!(!mapping_matches(&zone, &alert));
        assert!(mapping_matches(&same, &alert));
        assert!(mapping_matches(&fips, &alert));
        assert!(mapping_matches(&polygon, &alert));
        assert!(!mapping_matches(&miss, &alert));
        assert!(point_in_polygon(35.5, -97.5, &alert.areas[0].polygons[0]));
        assert!(!point_in_polygon(10.0, 10.0, &alert.areas[0].polygons[0]));
        let geo = parse_feed_body(live_cap_fixture(NWS_GEOJSON).as_bytes())
            .unwrap()
            .remove(0);
        assert!(mapping_matches(&zone, &geo));
    }

    #[test]
    fn nws_url_uses_zone_and_point() {
        let feed = CapFeedRow {
            id: "f".into(),
            name: "nws".into(),
            kind: KIND_NWS.into(),
            url: None,
            nws_zones: Some("OKZ025".into()),
            nws_counties: Some("OKC109".into()),
            nws_same: None,
            nws_fips: None,
            nws_area: None,
            nws_point: None,
            enabled: true,
            poll_interval_seconds: 60,
            min_severity: "Minor".into(),
            allowed_event_types: None,
            event_template_mapping: None,
            default_priority: 70,
            auto_clear: true,
            allow_test: false,
            created_by: None,
            created_at: "now".into(),
            last_polled_at: None,
            last_status: None,
            last_error: None,
            etag: None,
            last_modified: None,
            consecutive_failures: 0,
            backoff_until: None,
        };
        let url = nws_feed_url(&feed).unwrap();
        assert!(url.contains("zone=OKZ025,OKC109"));
        assert!(url.starts_with("https://api.weather.gov/alerts/active"));
    }

    #[tokio::test]
    async fn poll_creates_idempotent_update_cancel_and_site_targets() {
        let _guard = TEST_SERIAL.lock().await;
        let repository = crate::test_db::repo().await;
        register_tagged(&repository, "cap-hq", Some("HQ"), Some("West")).await;
        register_tagged(&repository, "cap-annex", Some("Annex"), Some("East")).await;
        let fetcher = ScriptedFetcher::new(live_cap_fixture(CAP_ALERT), 200);
        set_test_fetcher(Some(fetcher.clone()));
        let feed_id = insert_feed(
            &repository,
            "OK County CAP",
            "http://127.0.0.1:9/cap.xml",
            vec![AreaMappingInput {
                area_type: Some("ugc_county".into()),
                area_value: Some("OKC109".into()),
                target_scope: Some("site".into()),
                target_value: Some("HQ".into()),
            }],
            "Moderate",
        )
        .await;
        let mut feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        let first = poll_feed(&repository, &mut feed, false).await.unwrap();
        assert_eq!(first["created"], 1);
        let alerts = load_alert_rows(&repository).await.unwrap();
        let created = alerts
            .iter()
            .find(|alert| alert.source == SOURCE_CAP)
            .unwrap();
        assert_eq!(created.triggered_by.as_deref(), Some("OK County CAP"));
        assert_eq!(created.external_id.as_deref(), Some("CAP-OK-TORNADO-1"));
        assert_eq!(created.target_scope, SCOPE_CLIENTS);
        let delivery = winning_delivery_for(&repository, "cap-hq", Some(0))
            .await
            .unwrap()
            .expect("hq");
        assert_eq!(delivery.template.as_deref(), Some("shelter_in_place"));
        assert!(winning_delivery_for(&repository, "cap-annex", Some(0))
            .await
            .unwrap()
            .is_none());

        feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        let again = poll_feed(&repository, &mut feed, false).await.unwrap();
        assert_eq!(again["created"], 0);
        let after = load_alert_rows(&repository).await.unwrap();
        assert_eq!(
            after
                .iter()
                .filter(|alert| alert.source == SOURCE_CAP)
                .count(),
            1
        );

        set_test_fetcher(Some(ScriptedFetcher::new(live_cap_fixture(CAP_UPDATE), 200)));
        feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        feed.etag = None;
        let updated = poll_feed(&repository, &mut feed, false).await.unwrap();
        assert_eq!(updated["updated"], 1);
        let alerts = load_alert_rows(&repository).await.unwrap();
        let row = alerts.iter().find(|alert| alert.id == created.id).unwrap();
        assert_eq!(row.version, 2);
        assert_eq!(row.external_id.as_deref(), Some("CAP-OK-TORNADO-2"));
        assert!(row.title.contains("extended"));

        set_test_fetcher(Some(ScriptedFetcher::new(live_cap_fixture(CAP_CANCEL), 200)));
        feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        feed.etag = None;
        let cancelled = poll_feed(&repository, &mut feed, false).await.unwrap();
        assert_eq!(cancelled["cleared"], 1);
        assert!(winning_delivery_for(&repository, "cap-hq", Some(0))
            .await
            .unwrap()
            .is_none());
        set_test_fetcher(None);
    }

    #[tokio::test]
    async fn min_severity_and_test_status_do_not_create() {
        let _guard = TEST_SERIAL.lock().await;
        let repository = crate::test_db::repo().await;
        register_tagged(&repository, "cap-min-hq", Some("HQ"), None).await;
        set_test_fetcher(Some(ScriptedFetcher::new(live_cap_fixture(CAP_MINOR), 200)));
        let feed_id = insert_feed(
            &repository,
            "Severe only",
            "http://127.0.0.1:9/minor.xml",
            vec![county_mapping()],
            "Severe",
        )
        .await;
        let mut feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        let result = poll_feed(&repository, &mut feed, false).await.unwrap();
        assert_eq!(result["created"], 0);

        set_test_fetcher(Some(ScriptedFetcher::new(live_cap_fixture(CAP_TEST), 200)));
        feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        feed.etag = None;
        let tested = poll_feed(&repository, &mut feed, false).await.unwrap();
        assert_eq!(tested["created"], 0);
        set_test_fetcher(None);
    }

    #[tokio::test]
    async fn dry_run_creates_nothing_and_roles_are_enforced() {
        let _guard = TEST_SERIAL.lock().await;
        let repository = crate::test_db::repo().await;
        register_tagged(&repository, "cap-dry-hq", Some("HQ"), None).await;
        set_test_fetcher(Some(ScriptedFetcher::new(live_cap_fixture(CAP_ALERT), 200)));
        let feed_id = insert_feed(
            &repository,
            "Dry run feed",
            "http://127.0.0.1:9/cap.xml",
            vec![county_mapping()],
            "Minor",
        )
        .await;
        let denied = create_feed(
            State(repository.clone()),
            Extension(operator()),
            Json(FeedWriteRequest {
                name: Some("nope".into()),
                kind: Some("nws".into()),
                url: None,
                nws_zones: Some(json!(["OKZ025"])),
                nws_counties: None,
                nws_same: None,
                nws_fips: None,
                nws_area: None,
                nws_point: None,
                enabled: None,
                poll_interval_seconds: None,
                min_severity: None,
                allowed_event_types: None,
                event_template_mapping: None,
                default_priority: None,
                auto_clear: None,
                allow_test: None,
                mappings: None,
            }),
        )
        .await
        .expect_err("operator");
        assert_eq!(denied.0, StatusCode::FORBIDDEN);

        let listed = list_feeds(State(repository.clone()), Extension(viewer()))
            .await
            .expect("viewer list")
            .0;
        assert_eq!(listed["feeds"].as_array().unwrap().len(), 1);

        let dry = test_fetch(
            State(repository.clone()),
            Extension(admin()),
            Path(feed_id.clone()),
        )
        .await
        .expect("dry run")
        .0;
        assert_eq!(dry["alerts"][0]["matched"], true);
        assert!(load_alert_rows(&repository).await.unwrap().is_empty());

        let operator_test = test_fetch(
            State(repository.clone()),
            Extension(operator()),
            Path(feed_id),
        )
        .await
        .expect_err("operator test");
        assert_eq!(operator_test.0, StatusCode::FORBIDDEN);
        set_test_fetcher(None);
    }

    #[tokio::test]
    async fn conditional_get_304_and_error_backoff() {
        let _guard = TEST_SERIAL.lock().await;
        let repository = crate::test_db::repo().await;
        register_tagged(&repository, "cap-etag-hq", Some("HQ"), None).await;
        let fetcher = ScriptedFetcher::new(live_cap_fixture(CAP_ALERT), 200);
        set_test_fetcher(Some(fetcher.clone()));
        let feed_id = insert_feed(
            &repository,
            "ETag feed",
            "http://127.0.0.1:9/cap.xml",
            vec![county_mapping()],
            "Minor",
        )
        .await;
        let mut feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        poll_feed(&repository, &mut feed, false).await.unwrap();
        feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        assert_eq!(feed.etag.as_deref(), Some("\"cap-etag-1\""));

        struct NotModified;
        impl CapFetcher for NotModified {
            fn fetch(&self, request: FetchRequest) -> FetchFuture {
                assert_eq!(request.etag.as_deref(), Some("\"cap-etag-1\""));
                Box::pin(async move {
                    Ok(FetchResponse {
                        status: 304,
                        body: Vec::new(),
                        etag: Some("\"cap-etag-1\"".into()),
                        last_modified: None,
                    })
                })
            }
        }
        set_test_fetcher(Some(Arc::new(NotModified)));
        feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        let result = poll_feed(&repository, &mut feed, false).await.unwrap();
        assert_eq!(result["status"], "not_modified");
        let alerts = load_alert_rows(&repository).await.unwrap();
        assert_eq!(
            alerts
                .iter()
                .filter(|alert| alert.cleared_at.is_none())
                .count(),
            1
        );

        let failing = Arc::new(StatusFetcher {
            status: 500,
            calls: AtomicUsize::new(0),
        });
        set_test_fetcher(Some(failing.clone()));
        feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        feed.etag = None;
        let err = poll_feed(&repository, &mut feed, false)
            .await
            .expect_err("500");
        mark_feed_error(&repository, &mut feed, &err).await;
        feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        assert_eq!(feed.last_status.as_deref(), Some("error"));
        assert!(feed.consecutive_failures >= 1);
        assert!(feed.backoff_until.is_some());
        assert!(!feed_due(&feed, Utc::now()));
        set_test_fetcher(None);
    }

    #[tokio::test]
    async fn expiry_auto_clear_and_only_lock_holder_polls() {
        let _guard = TEST_SERIAL.lock().await;
        let repository = crate::test_db::repo().await;
        register_tagged(&repository, "cap-exp-hq", Some("HQ"), None).await;
        set_test_fetcher(Some(ScriptedFetcher::new(live_cap_fixture(CAP_ALERT), 200)));
        let feed_id = insert_feed(
            &repository,
            "Expiry feed",
            "http://127.0.0.1:9/cap.xml",
            vec![county_mapping()],
            "Minor",
        )
        .await;
        let mut feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        poll_feed(&repository, &mut feed, false).await.unwrap();
        let alerts = load_alert_rows(&repository).await.unwrap();
        let id = alerts[0].id.clone();
        store(&repository)
            .db()
            .await
            .unwrap()
            .execute(
                "UPDATE emergency_alerts SET expires_at=$1 WHERE id=$2",
                &[&"2020-01-01T00:00:00Z", &id],
            )
            .await
            .unwrap();
        feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        feed.etag = None;
        set_test_fetcher(Some(ScriptedFetcher::new(live_cap_fixture(CAP_ALERT), 200)));
        // Empty active set after expiry clear path: poll a cancel-less empty geojson.
        set_test_fetcher(Some(ScriptedFetcher::new(
            r#"{"type":"FeatureCollection","features":[]}"#,
            200,
        )));
        let cleared = poll_feed(&repository, &mut feed, false).await.unwrap();
        assert!(cleared["cleared"].as_u64().unwrap() >= 1);

        let held = crate::advisory_lock::try_acquire(
            repository.database_url(),
            crate::advisory_lock::JOB_EMERGENCY_CAP,
        )
        .await
        .unwrap()
        .expect("lock free");
        let skipped = poll_once_with_lock(&repository).await;
        assert!(
            skipped.is_none(),
            "second poller must skip while lock is held"
        );
        held.release().await;
        set_test_fetcher(Some(ScriptedFetcher::new(
            r#"{"type":"FeatureCollection","features":[]}"#,
            200,
        )));
        // Force the feed due again.
        store(&repository)
            .db()
            .await
            .unwrap()
            .execute(
                "UPDATE emergency_cap_feeds SET last_polled_at=NULL, backoff_until=NULL WHERE id=$1",
                &[&feed_id],
            )
            .await
            .unwrap();
        let ran = poll_once_with_lock(&repository).await;
        assert!(ran.is_some());
        set_test_fetcher(None);
    }

    #[tokio::test]
    async fn building_mapping_resolves_client_ids() {
        let _guard = TEST_SERIAL.lock().await;
        let repository = crate::test_db::repo().await;
        register_tagged(&repository, "cap-west", Some("HQ"), Some("West")).await;
        register_tagged(&repository, "cap-east", Some("HQ"), Some("East")).await;
        set_test_fetcher(Some(ScriptedFetcher::new(live_cap_fixture(NWS_GEOJSON), 200)));
        let created = create_feed(
            State(repository.clone()),
            Extension(admin()),
            Json(FeedWriteRequest {
                name: Some("NWS building".into()),
                kind: Some("nws".into()),
                url: Some("http://127.0.0.1:9/nws.json".into()),
                nws_zones: Some(json!(["OKZ025"])),
                nws_counties: None,
                nws_same: None,
                nws_fips: None,
                nws_area: None,
                nws_point: None,
                enabled: Some(true),
                poll_interval_seconds: Some(30),
                min_severity: Some("Minor".into()),
                allowed_event_types: None,
                event_template_mapping: None,
                default_priority: Some(70),
                auto_clear: Some(true),
                allow_test: Some(false),
                mappings: Some(vec![AreaMappingInput {
                    area_type: Some("ugc_zone".into()),
                    area_value: Some("OKZ025".into()),
                    target_scope: Some("building".into()),
                    target_value: Some("West".into()),
                }]),
            }),
        )
        .await
        .unwrap()
        .0;
        let feed_id = created["id"].as_str().unwrap().to_string();
        let mut feed = load_feed(&repository, &feed_id).await.unwrap().unwrap();
        let result = poll_feed(&repository, &mut feed, false).await.unwrap();
        assert_eq!(result["created"], 1);
        assert!(winning_delivery_for(&repository, "cap-west", Some(0))
            .await
            .unwrap()
            .is_some());
        assert!(winning_delivery_for(&repository, "cap-east", Some(0))
            .await
            .unwrap()
            .is_none());
        set_test_fetcher(None);
    }
}
