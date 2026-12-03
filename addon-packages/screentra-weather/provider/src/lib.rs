//! First-party Screentra weather provider (ABI `screentra_host_v1`).
//!
//! Channels answered (declared as `widget_provide` in the signed manifest):
//! * `forecast` `{lat, lon}` — NOAA/NWS forecast normalised to the response the core's
//!   `/api/weather/forecast` returned before Phase 3 (the core route is now a shim over this channel).
//! * `lookup` `{q, count}` — OpenStreetMap Nominatim place search (was `/api/weather/lookup`).
//!
//! Upstream access is only through the package's declared `network_egress` channels (`nws_points`,
//! `nws_forecast`, `nws_hourly`, `nws_alerts`, `nominatim`), fetched by the server.  A temporary
//! upstream failure is answered with `{"$error": "<code>"}` so the gateway serves its stale cache
//! (and does not count it against the provider's circuit breaker).

pub mod lookup;
pub mod nws;
pub mod time;
pub mod types;

use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use types::{Alerts, Feature, Period, Periods, Points};

/// What the provider needs from its host (the real ABI imports, or a test double).
pub trait Host {
    fn now(&mut self) -> i64;
    /// Fetch a declared `network_egress` channel; `None` on any failure.
    fn fetch(&mut self, channel: &str, params: Value) -> Option<Value> {
        self.fetch_raw(channel, params).and_then(|raw| fetched_payload(&raw))
    }
    /// Same, parsed straight into a typed view (skips everything the type does not name).
    fn fetch_typed<T: DeserializeOwned>(&mut self, channel: &str, params: Value) -> Option<T> {
        self.fetch_raw(channel, params).and_then(|raw| fetched_typed(&raw))
    }
    /// The host's raw JSON answer `{ok, status, payload, stale, at}` / `{ok:false, error}`.
    fn fetch_raw(&mut self, channel: &str, params: Value) -> Option<Vec<u8>>;
    fn publish(&mut self, channel: &str, value: Value);
    fn log(&mut self, level: i32, message: &str);
}

pub fn soft_error(code: &str) -> Value {
    json!({ "$error": code })
}

#[derive(serde::Deserialize)]
struct Answer<T> {
    ok: bool,
    #[serde(default)]
    stale: bool,
    #[serde(default = "none")]
    payload: Option<T>,
}
fn none<T>() -> Option<T> {
    None
}
/// The `payload` of a successful host fetch answer, parsed as `T`.  The server delivers JSON content types
/// (including `application/geo+json`, which NWS uses) already parsed; this add-on is pinned to a server
/// release that does so.
///
/// A `stale: true` answer (the gateway's egress cache serving an old copy because the upstream failed) counts
/// as a failure: the core never reused raw upstream documents, it answered from its cached *forecast* marked
/// stale, which is what the gateway does with the soft error this produces.
pub fn fetched_typed<T: DeserializeOwned>(raw: &[u8]) -> Option<T> {
    match serde_json::from_slice::<Answer<T>>(raw) {
        Ok(Answer { ok: true, stale: false, payload }) => payload,
        _ => None,
    }
}

pub fn fetched_payload(raw: &[u8]) -> Option<Value> {
    fetched_typed::<Value>(raw)
}

fn coord(params: &Value, key: &str, min: f64, max: f64) -> Option<f64> {
    let v: f64 = params.get(key)?.as_str()?.parse().ok()?;
    (v.is_finite() && (min..=max).contains(&v)).then_some(v)
}

pub fn forecast<H: Host>(host: &mut H, params: &Value, now: i64) -> Value {
    let (Some(lat), Some(lon)) = (coord(params, "lat", -90.0, 90.0), coord(params, "lon", -180.0, 180.0)) else {
        return json!({ "$error": "bad_params" });
    };
    let at = json!({ "lat": format!("{lat:.4}"), "lon": format!("{lon:.4}") });
    // NWS is authoritative for U.S. points. The points response supplies the correct forecast
    // office/grid URL; it is parsed strictly and must match the declared channel's shape.
    let Some(points) = host.fetch_typed::<Points>("nws_points", at.clone()) else { return soft_error("nws_unavailable") };
    let props = &points.properties.0;
    let Some((office, x, y)) = props.forecast.0.as_deref().and_then(|u| nws::grid_from_url(u, false)) else {
        return soft_error("nws_unavailable");
    };
    let Some(body) = host.fetch_typed::<Periods>("nws_forecast", json!({ "office": office, "x": x, "y": y })) else {
        return soft_error("nws_unavailable");
    };
    let unwrap = |p: Periods| -> Vec<Period> { p.properties.0.periods.0.unwrap_or_default().into_iter().map(|o| o.0).collect() };
    let periods = unwrap(body);
    let hourly_periods = props
        .forecastHourly
        .0
        .as_deref()
        .and_then(|u| nws::grid_from_url(u, true))
        .and_then(|(office, x, y)| host.fetch_typed::<Periods>("nws_hourly", json!({ "office": office, "x": x, "y": y })))
        .and_then(|p| p.properties.0.periods.0.map(|v| v.into_iter().map(|o| o.0).collect::<Vec<_>>()))
        .unwrap_or_default();
    let active_alerts: Vec<Feature> = host
        .fetch_typed::<Alerts>("nws_alerts", at)
        .and_then(|a| a.features.0)
        .map(|v| v.into_iter().map(|o| o.0).collect())
        .unwrap_or_default();
    let Some(out) = nws::build_forecast(&points, &periods, &hourly_periods, &active_alerts, now) else {
        return soft_error("nws_unavailable");
    };
    // Cross-add-on channel: the latest forecast summary, readable only by the add-ons the manifest's
    // `allow` list names (the calendar add-on once it is extracted).  Best effort.
    host.publish(
        "forecast_latest",
        json!({
            "lat": lat, "lon": lon,
            "timezone": out["timezone"],
            "fetched_at": out["weather_meta"]["fetched_at"],
            "daily": {
                "time": out["daily"]["time"],
                "weather_code": out["daily"]["weather_code"],
                "temperature_2m_max": out["daily"]["temperature_2m_max"],
                "temperature_2m_min": out["daily"]["temperature_2m_min"],
            }
        }),
    );
    out
}

/// Entry point shared by the wasm glue and the native tests.
pub fn provide<H: Host>(host: &mut H, request: &Value) -> Value {
    // `now` is only ever set by test harnesses; the server sends `{channel, params}`.
    let now = request.get("now").and_then(Value::as_i64).unwrap_or_else(|| host.now());
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    match request.get("channel").and_then(Value::as_str) {
        Some("forecast") => forecast(host, &params, now),
        Some("lookup") => lookup::lookup(host, &params),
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
        fn fetch_raw(&mut self, channel: &str, params: Value) -> Option<Vec<u8>> {
            let req = serde_json::to_vec(&serde_json::json!({ "channel": channel, "params": params })).ok()?;
            Some(unsafe { take(host_fetch(req.as_ptr(), req.len() as i32)) })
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

#[cfg(test)]
mod answer_tests {
    use super::*;

    #[test]
    fn a_stale_egress_answer_counts_as_an_upstream_failure() {
        assert_eq!(fetched_payload(br#"{"ok":true,"status":200,"payload":{"a":1},"stale":false,"at":"x"}"#), Some(json!({"a":1})));
        assert_eq!(fetched_payload(br#"{"ok":true,"status":200,"payload":{"a":1}}"#), Some(json!({"a":1})));
        assert_eq!(fetched_payload(br#"{"ok":true,"status":200,"payload":{"a":1},"stale":true,"at":"x"}"#), None);
        assert_eq!(fetched_payload(br#"{"ok":false,"error":"upstream_failed"}"#), None);
    }
}
