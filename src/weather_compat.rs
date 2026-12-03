//! Phase 3: weather moved out of the core into the bundled first-party add-on `screentra.weather`
//! (`addon-packages/screentra-weather`: a sandboxed WASM provider plus its widget frame).
//!
//! These are the **compatibility routes** for the old core endpoints, kept for two releases (0.1.10 and
//! 0.1.11; remove in 0.1.12).  They keep the old URLs, query parameters, response shapes, validation
//! messages and stale-cache metadata, and answer by calling the add-on's public `forecast` / `lookup`
//! provider channels in-process through the add-on gateway (fetch policy, cache, stale window, rate
//! limit, provider sandbox).  Nothing here talks to the network.
//!
//! The request validation and the result mapping are plain functions so they can be tested without the
//! global runtime (see `addon_runtime::weather_tests`).

use crate::addon_runtime::gateway::ChannelResponse;
use crate::addon_runtime::RuntimeError;
use axum::extract::Query;
use axum::http::StatusCode;
use axum::Json;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

pub const WEATHER_ADDON_ID: &str = "screentra.weather";
pub const STALE_REASON: &str = "NOAA/NWS provider unavailable; showing cached weather";
pub const FORECAST_UNAVAILABLE: &str = "NOAA/NWS weather provider unavailable";
pub const LOOKUP_UNAVAILABLE: &str = "Location lookup unavailable";

type ApiError = (StatusCode, String);

fn err(status: StatusCode, message: &str) -> ApiError {
    (status, message.to_string())
}

/// The old `/api/weather/forecast` validation, then the parameters the add-on channel takes.  The
/// coordinates are sent with four decimals, exactly what the old code put in the NWS URLs.
pub fn forecast_params(params: &HashMap<String, String>) -> Result<BTreeMap<String, String>, ApiError> {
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
    Ok(BTreeMap::from([("lat".to_string(), fixed4(lat)), ("lon".to_string(), fixed4(lon))]))
}

fn fixed4(v: f64) -> String {
    let s = format!("{v:.4}");
    // `-0.0000` is a valid number for the channel, but keep the cache key canonical.
    if s.trim_start_matches('-').chars().all(|c| c == '0' || c == '.') { "0.0000".to_string() } else { s }
}

/// The old `/api/weather/lookup` validation (`q` or `name`, trimmed, at most 100 bytes; `count` 1-10,
/// default 5).
pub fn lookup_params(params: &HashMap<String, String>) -> Result<BTreeMap<String, String>, ApiError> {
    let query = params
        .get("q")
        .or_else(|| params.get("name"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "Missing q parameter"))?;
    if query.len() > 100 {
        return Err(err(StatusCode::BAD_REQUEST, "Location query is too long"));
    }
    let count = params.get("count").and_then(|s| s.parse::<u8>().ok()).unwrap_or(5).clamp(1, 10);
    Ok(BTreeMap::from([("q".to_string(), query.to_string()), ("count".to_string(), count.to_string())]))
}

/// Errors that are about the add-on itself rather than the weather upstream.
fn addon_error(e: &RuntimeError, unavailable: &str) -> ApiError {
    match e.status {
        429 => err(StatusCode::TOO_MANY_REQUESTS, "Too many weather requests; try again shortly"),
        400 => err(StatusCode::BAD_REQUEST, "Invalid weather request"),
        403 | 404 | 410 | 503 => {
            log::warn!("weather compatibility route: the screentra.weather add-on is not usable ({e})");
            err(StatusCode::SERVICE_UNAVAILABLE, "Weather add-on is not installed, enabled or approved")
        }
        _ => err(StatusCode::BAD_GATEWAY, unavailable),
    }
}

/// `None` = the add-on runtime is switched off (`SCREENTRA_CAST_ADDON_WIDGETS=0`) or killed.
pub fn map_forecast(result: Option<Result<ChannelResponse, RuntimeError>>) -> Result<Value, ApiError> {
    match result {
        None => Err(err(StatusCode::SERVICE_UNAVAILABLE, "Weather add-on runtime is disabled")),
        Some(Err(e)) => Err(addon_error(&e, FORECAST_UNAVAILABLE)),
        Some(Ok(response)) => {
            let mut value = response.payload;
            if !value.get("daily").is_some_and(Value::is_object) {
                return Err(err(StatusCode::BAD_GATEWAY, FORECAST_UNAVAILABLE));
            }
            if response.stale {
                if let Some(meta) = value.get_mut("weather_meta").and_then(Value::as_object_mut) {
                    meta.insert("stale".to_string(), Value::Bool(true));
                    meta.insert("stale_reason".to_string(), Value::String(STALE_REASON.to_string()));
                }
            }
            Ok(value)
        }
    }
}

pub fn map_lookup(result: Option<Result<ChannelResponse, RuntimeError>>) -> Result<Value, ApiError> {
    match result {
        None => Err(err(StatusCode::SERVICE_UNAVAILABLE, "Weather add-on runtime is disabled")),
        Some(Err(e)) => Err(addon_error(&e, LOOKUP_UNAVAILABLE)),
        Some(Ok(response)) => {
            if !response.payload.get("results").is_some_and(Value::is_array) {
                return Err(err(StatusCode::BAD_GATEWAY, LOOKUP_UNAVAILABLE));
            }
            Ok(response.payload)
        }
    }
}

pub async fn forecast(Query(params): Query<HashMap<String, String>>) -> Result<Json<Value>, ApiError> {
    let channel_params = forecast_params(&params)?;
    let result = crate::addon_runtime::http::public_channel(WEATHER_ADDON_ID, "forecast", &channel_params).await;
    map_forecast(result).map(Json)
}

pub async fn lookup(Query(params): Query<HashMap<String, String>>) -> Result<Json<Value>, ApiError> {
    let channel_params = lookup_params(&params)?;
    let result = crate::addon_runtime::http::public_channel(WEATHER_ADDON_ID, "lookup", &channel_params).await;
    map_lookup(result).map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn forecast_validation_keeps_the_old_messages_and_four_decimals() {
        assert_eq!(forecast_params(&q(&[])).unwrap_err().1, "Missing or invalid lat");
        assert_eq!(forecast_params(&q(&[("lat", "10"), ("lon", "abc")])).unwrap_err().1, "Missing or invalid lon");
        assert_eq!(forecast_params(&q(&[("lat", "91"), ("lon", "0")])).unwrap_err().1, "Coordinates out of range");
        assert_eq!(forecast_params(&q(&[("lat", "NaN"), ("lon", "0")])).unwrap_err().1, "Coordinates out of range");
        let p = forecast_params(&q(&[("lat", "35.12345"), ("lon", "-97.4321")])).unwrap();
        // `{:.4}` rounds the exact binary value (35.12344999…), exactly as the core's NWS URL did.
        assert_eq!(p["lat"], "35.1234");
        assert_eq!(p["lon"], "-97.4321");
        let p = forecast_params(&q(&[("lat", "1e-9"), ("lon", "-0.00001")])).unwrap();
        assert_eq!((p["lat"].as_str(), p["lon"].as_str()), ("0.0000", "0.0000"));
    }

    #[test]
    fn lookup_validation_keeps_the_old_rules() {
        assert_eq!(lookup_params(&q(&[])).unwrap_err().1, "Missing q parameter");
        assert_eq!(lookup_params(&q(&[("q", "   ")])).unwrap_err().1, "Missing q parameter");
        assert_eq!(lookup_params(&q(&[("q", &"x".repeat(101))])).unwrap_err().1, "Location query is too long");
        let p = lookup_params(&q(&[("name", " Denver CO "), ("count", "99")])).unwrap();
        assert_eq!((p["q"].as_str(), p["count"].as_str()), ("Denver CO", "10"));
        assert_eq!(lookup_params(&q(&[("q", "x"), ("count", "zz")])).unwrap()["count"], "5");
        assert_eq!(lookup_params(&q(&[("q", "x"), ("count", "0")])).unwrap()["count"], "1");
    }

    #[test]
    fn results_map_to_the_old_shapes() {
        let ok = |payload: Value, stale: bool| Some(Ok(ChannelResponse { payload, stale, at: "t".into() }));
        let forecast = serde_json::json!({"daily": {}, "weather_meta": {"fetched_at": "x", "stale": false}});
        assert_eq!(map_forecast(ok(forecast.clone(), false)).unwrap(), forecast);
        let stale = map_forecast(ok(forecast, true)).unwrap();
        assert_eq!(stale["weather_meta"]["stale"], true);
        assert_eq!(stale["weather_meta"]["stale_reason"], STALE_REASON);
        let e = |status, code| Some(Err(RuntimeError::new(status, code, "m")));
        assert_eq!(map_forecast(e(502, "provider_unavailable")).unwrap_err(), err(StatusCode::BAD_GATEWAY, FORECAST_UNAVAILABLE));
        assert_eq!(map_forecast(e(404, "not_found")).unwrap_err().0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(map_forecast(e(429, "rate_limited")).unwrap_err().0, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(map_forecast(None).unwrap_err().0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(map_forecast(ok(serde_json::json!({"$error": "x"}), false)).unwrap_err().0, StatusCode::BAD_GATEWAY);
        assert_eq!(map_lookup(e(502, "provider_unavailable")).unwrap_err(), err(StatusCode::BAD_GATEWAY, LOOKUP_UNAVAILABLE));
        let results = serde_json::json!({"results": []});
        assert_eq!(map_lookup(ok(results.clone(), true)).unwrap(), results);
    }
}
