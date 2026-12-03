//! Phase 4: traffic moved out of the core into the bundled first-party add-on `screentra.traffic`
//! (`addon-packages/screentra-traffic`: a sandboxed WASM provider with the core's 23 feeds, plus its widget
//! frame).
//!
//! These are the **compatibility routes** for the old core endpoints, kept for two releases (0.1.10 and
//! 0.1.11; remove in 0.1.12).  They keep the old URLs, query parameters, validation messages, response
//! shapes and status codes, and answer by calling the add-on's public `events` / `map` provider channels
//! in-process through the add-on gateway (fetch policy, cache, stale window, rate limit, provider sandbox).
//! The admin editor, Python player client and cached player still read them.  Nothing here talks to the
//! network.  The old `PENNDOT_RCRS_*`, `TRAFFIC_511NY_API_KEY` and `GOOGLE_MAPS_STATIC_API_KEY` variables keep
//! working through `addon_runtime::secrets::LegacyEnvSecrets`.

use crate::addon_runtime::gateway::ChannelResponse;
use crate::addon_runtime::RuntimeError;
use axum::extract::Query;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

pub const TRAFFIC_ADDON_ID: &str = crate::addon_runtime::secrets::TRAFFIC_ADDON_ID;
pub const EVENTS_UNAVAILABLE: &str = "Traffic provider unavailable";
pub const MAP_UNAVAILABLE: &str = "Traffic map provider unavailable";
pub const MAP_NOT_CONFIGURED: &str = "Google Static Maps is not configured; set server-side GOOGLE_MAPS_STATIC_API_KEY";

type ApiError = (StatusCode, String);

fn err(status: StatusCode, message: &str) -> ApiError {
    (status, message.to_string())
}

/// Shortest round-trip text for a number, in exponent form when that is the shorter one (e.g. `1e-300`),
/// so it always fits the channel's 40-character string parameters and parses back to the same value.
pub fn num(v: f64) -> String {
    let plain = v.to_string();
    if plain.len() > 24 { format!("{v:e}") } else { plain }
}

fn coordinates(params: &HashMap<String, String>) -> Result<(f64, f64), ApiError> {
    let lat = params
        .get("lat")
        .and_then(|v| v.parse::<f64>().ok())
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "Missing or invalid lat"))?;
    let lon = params
        .get("lon")
        .and_then(|v| v.parse::<f64>().ok())
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "Missing or invalid lon"))?;
    if !lat.is_finite() || !lon.is_finite() || !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return Err(err(StatusCode::BAD_REQUEST, "Coordinates out of range"));
    }
    Ok((lat, lon))
}

/// The old `/api/traffic/events` validation (same parsing, clamp and messages), then the channel's parameters.
/// Values are sent in Rust's shortest round-trip form, so the provider parses back the very same numbers.
pub fn events_params(params: &HashMap<String, String>) -> Result<BTreeMap<String, String>, ApiError> {
    let (lat, lon) = coordinates(params)?;
    let radius_miles = params.get("radius_miles").and_then(|v| v.parse::<f64>().ok()).unwrap_or(25.0).clamp(1.0, 100.0);
    Ok(BTreeMap::from([
        ("lat".to_string(), num(lat)),
        ("lon".to_string(), num(lon)),
        ("radius_miles".to_string(), num(radius_miles)),
    ]))
}

/// The old `/api/traffic/map.png` validation, then the channel's parameters.
pub fn map_params(params: &HashMap<String, String>) -> Result<BTreeMap<String, String>, ApiError> {
    let (lat, lon) = coordinates(params)?;
    let mut out = BTreeMap::from([("lat".to_string(), num(lat)), ("lon".to_string(), num(lon))]);
    // The core lower-cased the category and drew every unknown one as "other"; only the three styled ones
    // need to travel (the provider applies the same table).
    if let Some(category) = params.get("category").map(|c| c.to_ascii_lowercase()).filter(|c| matches!(c.as_str(), "crash" | "closure" | "delay")) {
        out.insert("category".to_string(), category);
    }
    Ok(out)
}

/// Errors that are about the add-on itself rather than a traffic upstream.
fn addon_error(e: &RuntimeError, unavailable: &str) -> ApiError {
    match e.status {
        429 => err(StatusCode::TOO_MANY_REQUESTS, "Too many traffic requests; try again shortly"),
        400 => err(StatusCode::BAD_REQUEST, "Invalid traffic request"),
        403 | 404 | 410 | 503 => {
            log::warn!("traffic compatibility route: the screentra.traffic add-on is not usable ({e})");
            err(StatusCode::SERVICE_UNAVAILABLE, "Traffic add-on is not installed, enabled or approved")
        }
        _ => err(StatusCode::BAD_GATEWAY, unavailable),
    }
}

/// `None` = the add-on runtime is switched off (`SCREENTRA_CAST_ADDON_WIDGETS=0`) or killed.
pub fn map_events(result: Option<Result<ChannelResponse, RuntimeError>>) -> Result<Value, ApiError> {
    match result {
        None => Err(err(StatusCode::SERVICE_UNAVAILABLE, "Traffic add-on runtime is disabled")),
        Some(Err(e)) => Err(addon_error(&e, EVENTS_UNAVAILABLE)),
        Some(Ok(response)) => {
            // The core answered every success with `source` + `events`; anything else is not a traffic answer.
            if !response.payload.get("source").is_some_and(Value::is_string) || !response.payload.get("events").is_some_and(Value::is_array) {
                return Err(err(StatusCode::BAD_GATEWAY, EVENTS_UNAVAILABLE));
            }
            Ok(response.payload)
        }
    }
}

/// The image bytes and content type, with the old route's error messages.
pub fn map_image(result: Option<Result<ChannelResponse, RuntimeError>>) -> Result<(String, Vec<u8>), ApiError> {
    let response = match result {
        None => return Err(err(StatusCode::SERVICE_UNAVAILABLE, "Traffic add-on runtime is disabled")),
        Some(Err(e)) if e.message.contains("(not_an_image)") => {
            return Err(err(StatusCode::BAD_GATEWAY, "Google Static Maps returned a non-image response"))
        }
        Some(Err(e)) if e.message.contains("(not_configured)") => return Err(err(StatusCode::SERVICE_UNAVAILABLE, MAP_NOT_CONFIGURED)),
        Some(Err(e)) => return Err(addon_error(&e, MAP_UNAVAILABLE)),
        Some(Ok(r)) => r,
    };
    let content_type = response.payload.get("content_type").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
    if !content_type.starts_with("image/") {
        return Err(err(StatusCode::BAD_GATEWAY, "Google Static Maps returned a non-image response"));
    }
    let body = response
        .payload
        .get("base64")
        .and_then(Value::as_str)
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        .ok_or_else(|| err(StatusCode::BAD_GATEWAY, "Traffic map provider returned invalid content"))?;
    Ok((content_type, body))
}

pub async fn events(Query(params): Query<HashMap<String, String>>) -> Result<Json<Value>, ApiError> {
    let channel_params = events_params(&params)?;
    let result = crate::addon_runtime::http::public_channel(TRAFFIC_ADDON_ID, "events", &channel_params).await;
    map_events(result).map(Json)
}

pub async fn map(Query(params): Query<HashMap<String, String>>) -> Result<Response, ApiError> {
    let channel_params = map_params(&params)?;
    // The old route answered 503 before any upstream call when the key was not set.
    if !crate::addon_runtime::http::secret_configured(TRAFFIC_ADDON_ID, "google_maps_static_api_key") {
        return Err(err(StatusCode::SERVICE_UNAVAILABLE, MAP_NOT_CONFIGURED));
    }
    let result = crate::addon_runtime::http::public_channel(TRAFFIC_ADDON_ID, "map", &channel_params).await;
    let (content_type, body) = map_image(result)?;
    let content_type = HeaderValue::from_str(&content_type)
        .map_err(|_| err(StatusCode::BAD_GATEWAY, "Traffic map provider returned invalid content"))?;
    let mut headers = HeaderMap::new();
    headers.insert(axum::http::header::CONTENT_TYPE, content_type);
    headers.insert(axum::http::header::CACHE_CONTROL, HeaderValue::from_static("no-store, max-age=0"));
    headers.insert(axum::http::header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    Ok((headers, body).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn ok(payload: Value, stale: bool) -> Option<Result<ChannelResponse, RuntimeError>> {
        Some(Ok(ChannelResponse { payload, stale, at: "x".into() }))
    }

    #[test]
    fn events_validation_keeps_the_old_messages_clamp_and_numbers() {
        assert_eq!(events_params(&q(&[("lon", "1")])).unwrap_err(), err(StatusCode::BAD_REQUEST, "Missing or invalid lat"));
        assert_eq!(events_params(&q(&[("lat", "1")])).unwrap_err(), err(StatusCode::BAD_REQUEST, "Missing or invalid lon"));
        assert_eq!(events_params(&q(&[("lat", "100"), ("lon", "1")])).unwrap_err(), err(StatusCode::BAD_REQUEST, "Coordinates out of range"));
        assert_eq!(events_params(&q(&[("lat", "NaN"), ("lon", "1")])).unwrap_err(), err(StatusCode::BAD_REQUEST, "Coordinates out of range"));
        let p = events_params(&q(&[("lat", "40.27320"), ("lon", "-76.8867"), ("radius_miles", "500")])).unwrap();
        assert_eq!(p["lat"], "40.2732");
        assert_eq!(p["lon"], "-76.8867");
        assert_eq!(p["radius_miles"], "100");
        assert_eq!(events_params(&q(&[("lat", "1e1"), ("lon", "2"), ("radius_miles", "x")])).unwrap()["radius_miles"], "25");
        assert_eq!(events_params(&q(&[("lat", "1e1"), ("lon", "2")])).unwrap()["lat"], "10");
        assert!(map_params(&q(&[("lat", "200"), ("lon", "1")])).is_err());
        assert_eq!(map_params(&q(&[("lat", "1"), ("lon", "2"), ("category", "CRASH")])).unwrap()["category"], "crash");
        assert!(!map_params(&q(&[("lat", "1"), ("lon", "2"), ("category", "..")])).unwrap().contains_key("category"));
        let tiny = events_params(&q(&[("lat", "1e-300"), ("lon", "-0.000000000000000000000000000001")])).unwrap();
        assert_eq!(tiny["lat"], "1e-300");
        assert_eq!(tiny["lat"].parse::<f64>().unwrap(), 1e-300);
        assert!(tiny["lon"].len() <= 40 && tiny["lon"].parse::<f64>().unwrap() == -1e-30);
    }

    #[test]
    fn results_map_to_the_old_statuses_and_messages() {
        let body = serde_json::json!({"source": "wzdx", "events": []});
        assert_eq!(map_events(ok(body.clone(), false)).unwrap(), body);
        assert_eq!(map_events(ok(body.clone(), true)).unwrap(), body, "a stale answer is still the last good answer");
        assert_eq!(map_events(ok(serde_json::json!({"x": 1}), false)).unwrap_err().0, StatusCode::BAD_GATEWAY);
        let soft = RuntimeError::new(502, "provider_unavailable", "the provider has no data (upstream_unavailable)");
        assert_eq!(map_events(Some(Err(soft))).unwrap_err(), err(StatusCode::BAD_GATEWAY, EVENTS_UNAVAILABLE));
        assert_eq!(map_events(None).unwrap_err().0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(map_events(Some(Err(RuntimeError::new(404, "not_found", "x")))).unwrap_err().0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(map_events(Some(Err(RuntimeError::new(429, "rate_limited", "x")))).unwrap_err().0, StatusCode::TOO_MANY_REQUESTS);
        let img = serde_json::json!({"content_type": "image/png", "base64": "iVBORw=="});
        assert_eq!(map_image(ok(img, false)).unwrap(), ("image/png".to_string(), vec![0x89, b'P', b'N', b'G']));
        let soft = |code: &str| Some(Err(RuntimeError::new(502, "provider_unavailable", format!("the provider has no data ({code})"))));
        assert_eq!(map_image(soft("not_an_image")).unwrap_err().1, "Google Static Maps returned a non-image response");
        assert_eq!(map_image(soft("not_configured")).unwrap_err(), err(StatusCode::SERVICE_UNAVAILABLE, MAP_NOT_CONFIGURED));
        assert_eq!(map_image(soft("upstream_unavailable")).unwrap_err(), err(StatusCode::BAD_GATEWAY, MAP_UNAVAILABLE));
        assert_eq!(map_image(ok(serde_json::json!({"content_type": "text/html", "base64": ""}), false)).unwrap_err().0, StatusCode::BAD_GATEWAY);
    }
}

#[cfg(test)]
mod float_tests {
    /// Phase 4 live parity: a provider answer is serialized (shortest round-trip) by the add-on and parsed again
    /// by the helper and the gateway.  Those re-parses must be exact (`float_roundtrip`), or a value the core
    /// produced moves by 1 ULP (e.g. `-96.71214699999999` -> `-96.712147`).
    #[test]
    fn provider_output_numbers_reparse_exactly() {
        for text in ["-96.71214699999999", "40.827076999999996", "40.827077"] {
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            assert_eq!(v.to_string(), text);
        }
    }
}
