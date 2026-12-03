//! The provider must reproduce the core's pre-Phase-3 golden (`tests/golden/weather_forecast_nws.json`,
//! recorded from `src/api.rs` before the code moved) from the same canned NWS payloads.

use screentra_weather_provider::{provide, Host};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn period(start: &str, day: bool, temp: i64, wind: &str, short: &str, pop: Option<i64>) -> Value {
    json!({"startTime": start, "endTime": start, "isDaytime": day, "temperature": temp, "windSpeed": wind, "shortForecast": short, "probabilityOfPrecipitation": {"value": pop}})
}

/// Same fixtures as `write_nws_fixtures` in the core's `src/api/characterization.rs`.
pub fn fixtures() -> BTreeMap<&'static str, Value> {
    let mut m = BTreeMap::new();
    m.insert("nws_points", json!({"properties": {
        "forecast": "https://api.weather.gov/gridpoints/TST/10,10/forecast",
        "forecastHourly": "https://api.weather.gov/gridpoints/TST/10,10/forecast/hourly",
        "timeZone": "America/Chicago"
    }}));
    m.insert("nws_forecast", json!({"properties": {"periods": [
        period("2020-03-02T06:00:00-06:00", true, 61, "5 to 15 mph", "Patchy Fog then Partly Sunny", Some(20)),
        period("2020-03-02T18:00:00-06:00", false, 44, "10 mph", "Chance Showers And Thunderstorms", Some(40)),
        period("2020-03-03T06:00:00-06:00", true, 66, "15 mph", "Mostly Sunny", None),
        period("2020-03-03T18:00:00-06:00", false, 48, "5 mph", "Clear", Some(0)),
        period("2020-03-04T06:00:00-06:00", true, 58, "20 to 25 mph", "Rain And Snow Showers", Some(70))
    ]}}));
    m.insert("nws_hourly", json!({"properties": {"periods": [
        period("2020-03-02T07:00:00-06:00", true, 50, "5 mph", "Patchy Fog", Some(10)),
        period("2020-03-02T09:00:00-06:00", true, 53, "5 mph", "Patchy Fog", Some(10)),
        period("2020-03-02T11:00:00-06:00", true, 58, "8 mph", "Partly Sunny", Some(15)),
        period("2020-03-02T12:00:00-06:00", true, 60, "9 mph", "Partly Sunny", Some(25)),
        period("2020-03-02T15:00:00-06:00", true, 61, "10 mph", "Sunny", Some(5)),
        period("2020-03-02T22:00:00-06:00", false, 44, "10 mph", "Chance Showers", Some(30)),
        period("2020-03-04T13:00:00-06:00", true, 55, "20 mph", "Light Snow", Some(70)),
        period("2020-03-04T23:00:00-06:00", false, 40, "10 mph", "Cloudy", Some(20))
    ]}}));
    m.insert("nws_alerts", json!({"features": [
        {"properties": {"event": "Dense Fog Advisory", "onset": "2020-03-02T05:00:00-06:00", "ends": "2020-03-02T10:00:00-06:00"}},
        {"properties": {"event": "Flood Watch", "effective": "2020-03-03T00:00:00-06:00", "expires": "2020-03-04T12:00:00-06:00"}},
        {"properties": {"event": "Flood Watch", "onset": "2020-03-03T01:00:00-06:00", "ends": "2020-03-03T02:00:00-06:00"}},
        {"properties": {"event": "  ", "onset": "2020-03-02T01:00:00-06:00", "ends": "2020-03-05T02:00:00-06:00"}},
        {"properties": {"event": "No Dates"}}
    ]}));
    m
}

pub struct Fake {
    pub data: BTreeMap<&'static str, Value>,
    pub fetches: Vec<(String, Value)>,
    pub published: Vec<(String, Value)>,
    pub fail: bool,
}

impl Host for Fake {
    fn now(&mut self) -> i64 {
        1_583_150_400
    }
    fn fetch_raw(&mut self, channel: &str, params: Value) -> Option<Vec<u8>> {
        self.fetches.push((channel.to_string(), params));
        let answer = match (self.fail, self.data.get(channel)) {
            (false, Some(v)) => json!({"ok": true, "status": 200, "payload": v, "stale": false, "at": "x"}),
            _ => json!({"ok": false, "error": "upstream"}),
        };
        Some(serde_json::to_vec(&answer).unwrap())
    }
    fn publish(&mut self, channel: &str, value: Value) {
        self.published.push((channel.to_string(), value));
    }
    fn log(&mut self, _: i32, _: &str) {}
}

#[test]
fn reproduces_the_core_golden() {
    let golden: Value = serde_json::from_str(include_str!("../../../../tests/golden/weather_forecast_nws.json")).unwrap();
    let mut host = Fake { data: fixtures(), fetches: vec![], published: vec![], fail: false };
    let mut out = provide(&mut host, &json!({"channel": "forecast", "params": {"lat": "35.12340", "lon": "-97.43210"}}));
    assert_eq!(out["weather_meta"]["fetched_at"], "2020-03-02T12:00:00+00:00");
    out["weather_meta"]["fetched_at"] = golden["fresh"]["weather_meta"]["fetched_at"].clone();
    assert_eq!(out, golden["fresh"]);
    // The upstream calls are exactly the declared channels, with the core's `{:.4}` point formatting.
    let calls: Vec<String> = host.fetches.iter().map(|(c, p)| format!("{c} {p}")).collect();
    assert_eq!(calls, vec![
        r#"nws_points {"lat":"35.1234","lon":"-97.4321"}"#,
        r#"nws_forecast {"office":"TST","x":"10","y":"10"}"#,
        r#"nws_hourly {"office":"TST","x":"10","y":"10"}"#,
        r#"nws_alerts {"lat":"35.1234","lon":"-97.4321"}"#,
    ]);
    assert_eq!(host.published.len(), 1);
    assert_eq!(host.published[0].1["daily"]["weather_code"], json!([2, 1, 71]));
}

#[test]
fn upstream_failure_is_a_soft_error() {
    let mut host = Fake { data: fixtures(), fetches: vec![], published: vec![], fail: true };
    let out = provide(&mut host, &json!({"channel": "forecast", "params": {"lat": "12.3456", "lon": "-45.6789"}}));
    assert_eq!(out, json!({"$error": "nws_unavailable"}));
    assert_eq!(host.fetches.len(), 1, "only points was tried");
    let out = provide(&mut host, &json!({"channel": "lookup", "params": {"q": "Denver CO"}}));
    assert_eq!(out, json!({"$error": "lookup_unavailable"}));
    let out = provide(&mut host, &json!({"channel": "forecast", "params": {"lat": "91", "lon": "0"}}));
    assert_eq!(out, json!({"$error": "bad_params"}));
    let out = provide(&mut host, &json!({"channel": "nope"}));
    assert_eq!(out, json!({"$error": "unknown_channel"}));
}

#[test]
fn hostile_points_urls_are_not_followed() {
    let mut data = fixtures();
    data.insert("nws_points", json!({"properties": {"forecast": "https://169.254.169.254/latest/meta-data", "forecastHourly": "https://api.weather.gov/gridpoints/TST/10,10/forecast/hourly"}}));
    let mut host = Fake { data, fetches: vec![], published: vec![], fail: false };
    let out = provide(&mut host, &json!({"channel": "forecast", "params": {"lat": "35", "lon": "-97"}}));
    assert_eq!(out, json!({"$error": "nws_unavailable"}));
    assert_eq!(host.fetches.len(), 1);
}

#[test]
fn current_reading_uses_the_hourly_period_covering_now() {
    let mut data = fixtures();
    data.insert("nws_hourly", json!({"properties": {"periods": [
        {"startTime": "2020-03-02T07:00:00-06:00", "endTime": "2020-03-02T08:00:00-06:00", "isDaytime": true, "temperature": 50, "windSpeed": "5 mph", "shortForecast": "Patchy Fog"},
        {"startTime": "2020-03-02T08:00:00-06:00", "endTime": "2020-03-02T09:00:00-06:00", "isDaytime": true, "temperature": 52, "windSpeed": "7 mph", "shortForecast": "Sunny"}
    ]}}));
    let mut host = Fake { data, fetches: vec![], published: vec![], fail: false };
    // 08:30 CST = 14:30 UTC
    let out = provide(&mut host, &json!({"channel": "forecast", "params": {"lat": "35", "lon": "-97"}, "now": 1_583_159_400}));
    assert_eq!(out["current_weather"], json!({"temperature": 52.0, "weathercode": 0, "windspeed": 7.0, "is_daytime": true}));
}

#[test]
fn lookup_tries_the_comma_candidate_and_normalises() {
    let mut data = BTreeMap::new();
    data.insert("nominatim", json!([{"name": "Denver", "lat": "39.7392", "lon": "-104.9903", "address": {"country": "United States", "state": "Colorado"}}]));
    let mut host = Fake { data, fetches: vec![], published: vec![], fail: false };
    let out = provide(&mut host, &json!({"channel": "lookup", "params": {"q": " Denver CO ", "count": "3"}}));
    assert_eq!(out["results"][0]["latitude"], json!(39.7392));
    assert_eq!(host.fetches[0].1, json!({"q": "Denver CO", "limit": "3"}));
}

/// The core's `weather_nws_text_helpers` golden (recorded before the move) still holds for the moved code.
#[test]
fn reproduces_the_core_text_helper_golden() {
    use screentra_weather_provider::nws::{nws_wind_speed, weather_code_from_nws};
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tests/golden/weather_nws_text_helpers.json");
    let golden: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for row in golden["codes"].as_array().unwrap() {
        let text = row[0].as_str().unwrap();
        assert_eq!(json!(weather_code_from_nws(text)), row[1], "{text}");
    }
    for row in golden["winds"].as_array().unwrap() {
        let text = row[0].as_str().unwrap();
        assert_eq!(json!(nws_wind_speed(text)), row[1], "{text}");
    }
    assert_eq!(golden["codes"].as_array().unwrap().len(), 12);
    assert_eq!(golden["winds"].as_array().unwrap().len(), 5);
}
