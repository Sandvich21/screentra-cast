//! First-party Screentra traffic provider (ABI `screentra_host_v1`).
//!
//! Channels answered (declared as public `widget_provide` channels in the signed manifest):
//! * `events` `{lat, lon, radius_miles?}` — the response the core's `/api/traffic/events` returned before
//!   Phase 4, byte for byte apart from `fetched_at` (the core route is now a shim over this channel).
//! * `map` `{lat, lon, category?}` — the Google Static Maps snippet (`/api/traffic/map.png`), as
//!   `{content_type, base64}`.
//!
//! Upstream access is only through the package's declared `network_egress` channels (see `channels.json` and
//! `gen_channels.py`); keys and the PennDOT login are server-side secret slots the provider never sees.  A
//! failed upstream is answered with `{"$error": "<code>"}` so the gateway can serve its stale cache.

pub mod core;
pub mod http;

#[cfg(test)]
pub(crate) mod golden;

use crate::core::{TrafficProvider, TrafficQuery};
use serde_json::{json, Value};

/// What the provider needs from its host (the real ABI imports, or a test double).
pub trait Host {
    fn now(&mut self) -> i64;
    /// One host `fetch` (`{channel, params}` or `{batch: [...]}`); the host's JSON answer.
    fn fetch_json(&mut self, request: &Value) -> Option<Value>;
    fn publish(&mut self, channel: &str, value: Value);
    fn log(&mut self, level: i32, message: &str);
}

struct Fetcher<'h, H: Host>(&'h mut H);
impl<H: Host> http::Fetch for Fetcher<'_, H> {
    fn fetch_json(&mut self, request: &Value) -> Option<Value> {
        self.0.fetch_json(request)
    }
}

pub fn soft_error(code: &str) -> Value {
    json!({ "$error": code })
}

fn rfc3339(now: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(now, 0).unwrap_or_default().to_rfc3339()
}

fn param<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

/// The core's validation (same parsing, same order), as `(lat, lon, radius_miles)` or the core's error text.
pub fn parse_events_query(params: &Value) -> Result<TrafficQuery, (u16, &'static str)> {
    let lat = param(params, "lat").and_then(|v| v.parse::<f64>().ok()).ok_or((400, "Missing or invalid lat"))?;
    let lon = param(params, "lon").and_then(|v| v.parse::<f64>().ok()).ok_or((400, "Missing or invalid lon"))?;
    let radius_miles = param(params, "radius_miles").and_then(|v| v.parse::<f64>().ok()).unwrap_or(25.0).clamp(1.0, 100.0);
    if !lat.is_finite() || !lon.is_finite() || !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return Err((400, "Coordinates out of range"));
    }
    Ok(TrafficQuery { lat, lon, radius_miles })
}

/// The `message` the core attached for each provider (None = no `available`/`message` fields at all).
fn provider_message(provider: TrafficProvider) -> Option<&'static str> {
    use TrafficProvider::*;
    Some(match provider {
        Public511Pa => "Public 511PA map feed; coverage may be incomplete or delayed",
        MarylandChart => "Maryland CHART public feed; coverage may be incomplete or delayed",
        NewYork511 => "New York 511 feed; coverage may be incomplete or delayed",
        Manitoba511 => "Manitoba 511 public ArcGIS feed; coverage may be incomplete or delayed",
        Saskatchewan511 => "Saskatchewan 511 public feed; coverage may be incomplete or delayed",
        p if p.is_ibi511() => "Public provincial 511 feed; coverage may be incomplete or delayed",
        TennesseeWazeSmartway => "Tennessee Smartway public ArcGIS feed; coverage may be incomplete or delayed",
        NorthwestTerritoriesDrivenwt => "DriveNWT public feed; coverage may be incomplete or delayed",
        ArkansasIdrive => "IDrive Arkansas public closure feed; coverage may be incomplete or delayed",
        Nebraska511 => "Nebraska 511 public ArcGIS feed; coverage may be incomplete or delayed",
        WestVirginia511 => "WV511 public KML feed; coverage may be incomplete or delayed",
        AlabamaAlgoTraffic => "ALGO Traffic public feed; coverage may be incomplete or delayed",
        ConnecticutCtroads => "Connecticut CTroads public feed; coverage may be incomplete or delayed",
        MontanaIteris511 | SouthDakotaIteris511 | SouthCarolinaIteris511 => {
            "Public state 511 GeoJSON feed; coverage may be incomplete or delayed"
        }
        Wzdx => "Public WZDx work-zone feed; coverage may be incomplete or delayed",
        Open511BritishColumbia => "BC Open511 feed; coverage may be incomplete or delayed",
        _ => return None,
    })
}

/// The core's `traffic_events` answer for a fetched provider (same fields; `json!` sorts keys, as the core's did).
pub fn events_response(provider: TrafficProvider, query: &TrafficQuery, events: Vec<Value>, fetched_at: &str) -> Value {
    let center = json!({"lat": query.lat, "lon": query.lon});
    match provider_message(provider) {
        // 511PA and Maryland never had `available`.
        Some(message) if matches!(provider, TrafficProvider::Public511Pa | TrafficProvider::MarylandChart) => json!({
            "source": provider.source(), "configured": true, "delayed_or_incomplete": provider.delayed_or_incomplete(),
            "fetched_at": fetched_at, "center": center, "radius_miles": query.radius_miles, "events": events, "message": message
        }),
        Some(message) => json!({
            "source": provider.source(), "configured": true, "available": true,
            "delayed_or_incomplete": provider.delayed_or_incomplete(), "fetched_at": fetched_at, "center": center,
            "radius_miles": query.radius_miles, "events": events, "message": message
        }),
        None => json!({
            "source": provider.source(), "configured": true, "fetched_at": fetched_at, "center": center,
            "radius_miles": query.radius_miles, "events": events
        }),
    }
}

pub fn unconfigured_new_york(query: &TrafficQuery, fetched_at: &str) -> Value {
    json!({
        "source": TrafficProvider::NewYork511.source(), "configured": false, "available": false,
        "delayed_or_incomplete": true, "fetched_at": fetched_at, "center": {"lat": query.lat, "lon": query.lon},
        "radius_miles": query.radius_miles, "events": [],
        "message": "New York 511 provider requires server-side TRAFFIC_511NY_API_KEY"
    })
}

pub fn unsupported_region(provider: TrafficProvider, query: &TrafficQuery, fetched_at: &str) -> Value {
    json!({
        "source": provider.source(), "configured": false, "available": false, "delayed_or_incomplete": false,
        "fetched_at": fetched_at, "center": {"lat": query.lat, "lon": query.lon}, "radius_miles": query.radius_miles,
        "events": [], "message": "No traffic provider is available for this location"
    })
}

/// Fetch with the provider the core would pick.  The core picked PennDOT RCRS when its login was configured and
/// asked for the NY key before fetching; here the provider tries the keyed channel and the server answers
/// `secret_missing` when the slot is empty, which leads to the same choice.
pub fn events<H: Host>(host: &mut H, params: &Value, now: i64) -> Value {
    let query = match parse_events_query(params) {
        Ok(q) => q,
        Err(_) => return soft_error("bad_params"),
    };
    let fetched_at = rfc3339(now);
    let mut provider = TrafficProvider::select(&query, Some("configured"), Some("configured"));
    if !provider.is_available() {
        return unsupported_region(provider, &query, &fetched_at);
    }
    let client = http::Client::new();
    let _ = http::take_secret_missing();
    let mut result = http::block_on(&mut Fetcher(host), provider.fetch(&client, &query, Some("configured"), Some("configured"), Some("configured")));
    let secret_missing = http::take_secret_missing();
    if result.is_err() && secret_missing && provider == TrafficProvider::PennDotRcrs {
        provider = TrafficProvider::Public511Pa;
        result = http::block_on(&mut Fetcher(host), provider.fetch(&client, &query, None, None, None));
    } else if result.is_err() && secret_missing && provider == TrafficProvider::NewYork511 {
        return unconfigured_new_york(&query, &fetched_at);
    }
    let events = match result {
        Ok(events) => events,
        Err(error) => {
            host.log(2, &format!("traffic provider {} failed: {error}", provider.source()));
            return soft_error("upstream_unavailable");
        }
    };
    let out = events_response(provider, &query, events, &fetched_at);
    publish_latest(host, &out);
    out
}

/// Cross-add-on channel: a compact summary of the latest answer, readable only by the add-ons the manifest's
/// `allow` list names (the calendar add-on once it is extracted).  Best effort.
fn publish_latest<H: Host>(host: &mut H, out: &Value) {
    let events: Vec<Value> = out["events"]
        .as_array()
        .map(|list| {
            list.iter()
                .take(50)
                .map(|e| json!({
                    "id": e["id"], "category": e["category"], "event_type": e["event_type"], "road": e["road"],
                    "distance_miles": e["distance_miles"], "last_update": e["last_update"],
                }))
                .collect()
        })
        .unwrap_or_default();
    host.publish(
        "events_latest",
        json!({
            "source": out["source"], "center": out["center"], "radius_miles": out["radius_miles"],
            "fetched_at": out["fetched_at"], "count": out["events"].as_array().map_or(0, Vec::len), "events": events,
        }),
    );
}

/// The core's map snippet parameters: `(center, markers)` for the Google Static Maps channel.
pub fn map_params(lat: f64, lon: f64, category: Option<&str>) -> (String, String) {
    let category = category.map(|value| value.to_ascii_lowercase()).unwrap_or_else(|| "other".to_string());
    let (marker_color, marker_label) = match category.as_str() {
        "crash" => ("red", "C"),
        "closure" => ("orange", "R"),
        "delay" => ("yellow", "D"),
        _ => ("blue", "T"),
    };
    let coordinate = format!("{lat:.6},{lon:.6}");
    let marker = format!("color:{marker_color}|label:{marker_label}|{coordinate}");
    (coordinate, marker)
}

pub fn map<H: Host>(host: &mut H, params: &Value) -> Value {
    let lat = param(params, "lat").and_then(|v| v.parse::<f64>().ok());
    let lon = param(params, "lon").and_then(|v| v.parse::<f64>().ok());
    let (Some(lat), Some(lon)) = (lat, lon) else { return soft_error("bad_params") };
    if !lat.is_finite() || !lon.is_finite() || !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return soft_error("bad_params");
    }
    let (center, markers) = map_params(lat, lon, param(params, "category"));
    let answer = host.fetch_json(&json!({ "channel": "google_static_map", "params": { "center": center, "markers": markers } }));
    let _ = http::take_secret_missing();
    match http::answer_to_response(answer.as_ref()) {
        Ok(r) if r.status().is_success() => {
            let content_type = r.content_type().unwrap_or("").to_ascii_lowercase();
            if !content_type.starts_with("image/") {
                return soft_error("not_an_image");
            }
            use base64::Engine as _;
            json!({ "content_type": content_type, "base64": base64::engine::general_purpose::STANDARD.encode(r.bytes()) })
        }
        _ if http::take_secret_missing() => soft_error("not_configured"),
        _ => soft_error("upstream_unavailable"),
    }
}

/// Entry point shared by the wasm glue and the native tests.
pub fn provide<H: Host>(host: &mut H, request: &Value) -> Value {
    // `now` is only ever set by test harnesses; the server sends `{channel, params}`.
    let now = request.get("now").and_then(Value::as_i64).unwrap_or_else(|| host.now());
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    match request.get("channel").and_then(Value::as_str) {
        Some("events") => events(host, &params, now),
        Some("map") => map(host, &params),
        _ => soft_error("unknown_channel"),
    }
}

#[cfg(target_arch = "wasm32")]
mod abi {
    use super::{provide, Host};
    use serde_json::Value;
    use std::alloc::{alloc as raw_alloc, dealloc, Layout};

    #[link(wasm_import_module = "screentra_host_v1")]
    extern "C" {
        fn host_log(level: i32, ptr: *const u8, len: i32);
        fn host_now() -> i64;
        fn host_fetch(ptr: *const u8, len: i32) -> i64;
        fn host_publish(ptr: *const u8, len: i32) -> i64;
    }

    /// The previous call's answer; freed by `reset` (called by the host before every call).
    static mut LAST_OUTPUT: Option<Vec<u8>> = None;

    unsafe fn take(packed: i64) -> Vec<u8> {
        let ptr = (packed >> 32) as u32 as usize as *mut u8;
        let len = (packed & 0xffff_ffff) as usize;
        if ptr.is_null() || len == 0 {
            return Vec::new();
        }
        // Allocated by our `alloc` with exactly this length.
        let out = std::slice::from_raw_parts(ptr, len).to_vec();
        dealloc(ptr, Layout::from_size_align_unchecked(len, 1));
        out
    }

    struct Wasm;
    impl Host for Wasm {
        fn now(&mut self) -> i64 {
            unsafe { host_now() }
        }
        fn fetch_json(&mut self, request: &Value) -> Option<Value> {
            let req = serde_json::to_vec(request).ok()?;
            let raw = unsafe { take(host_fetch(req.as_ptr(), req.len() as i32)) };
            serde_json::from_slice(&raw).ok()
        }
        fn publish(&mut self, channel: &str, value: Value) {
            if let Ok(req) = serde_json::to_vec(&serde_json::json!({ "channel": channel, "value": value })) {
                let _ = unsafe { take(host_publish(req.as_ptr(), req.len() as i32)) };
            }
        }
        fn log(&mut self, level: i32, message: &str) {
            unsafe { host_log(level, message.as_ptr(), message.len() as i32) }
        }
    }

    #[no_mangle]
    pub extern "C" fn abi_version() -> i32 {
        1
    }

    #[no_mangle]
    pub extern "C" fn alloc(len: i32) -> i32 {
        if len <= 0 {
            return 0;
        }
        unsafe { raw_alloc(Layout::from_size_align_unchecked(len as usize, 1)) as usize as i32 }
    }

    #[no_mangle]
    #[allow(static_mut_refs)]
    pub extern "C" fn reset() {
        unsafe { LAST_OUTPUT = None };
    }

    #[export_name = "provide"]
    #[allow(static_mut_refs)]
    pub extern "C" fn provide_abi(ptr: i32, len: i32) -> i64 {
        let input = unsafe { take(((ptr as u32 as i64) << 32) | (len as u32 as i64)) };
        let request: Value = serde_json::from_slice(&input).unwrap_or(Value::Null);
        drop(input);
        let answer = provide(&mut Wasm, &request);
        let bytes = serde_json::to_vec(&answer).unwrap_or_else(|_| b"{\"$error\":\"encode\"}".to_vec());
        let packed = ((bytes.as_ptr() as usize as i64) << 32) | bytes.len() as i64;
        unsafe { LAST_OUTPUT = Some(bytes) };
        packed
    }
}
