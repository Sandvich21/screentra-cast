//! NOAA/NWS forecast normalisation.  Moved verbatim (behaviour-wise) from the core server's
//! `src/api.rs` (`weather_code_from_nws`, `nws_*`, `weather_forecast`) in Phase 3; only the transport
//! (host `fetch` instead of `curl`) and the clock (host seconds instead of `chrono::Utc::now`) changed.

use crate::time::{format_utc, parse_rfc3339};
use crate::types::{Feature, Period, Points};
use serde_json::{json, Value};

pub fn weather_code_from_nws(text: &str) -> i32 {
    // NWS uses phrases such as "Patchy Fog then Partly Sunny" for a
    // daytime period.  The old first-match parser reported fog for the
    // entire day.  For a daily icon, the final/prevailing clause is the
    // useful one; hourly data below provides the more exact day/night code.
    let t = text.to_ascii_lowercase();
    let prevailing = t.rsplit(" then ").next().unwrap_or(&t).trim();
    if prevailing.contains("thunder") { return 95; }
    if prevailing.contains("snow") || prevailing.contains("flurr") { return 71; }
    if prevailing.contains("sleet") || prevailing.contains("freezing") { return 66; }
    if prevailing.contains("drizzle") { return 53; }
    if prevailing.contains("rain") || prevailing.contains("shower") { return 63; }
    if prevailing.contains("fog") { return 45; }
    if prevailing.contains("partly") { return 2; }
    if prevailing.contains("mostly sunny") { return 1; }
    if prevailing.contains("sunny") || prevailing.contains("clear") { return 0; }
    if prevailing.contains("cloud") || prevailing.contains("overcast") { return 3; }
    0
}

pub fn nws_wind_speed(text: &str) -> f64 {
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .filter_map(|part| part.parse::<f64>().ok())
        .fold(0.0, f64::max)
}

fn short(p: &Period) -> &str {
    p.shortForecast.0.as_deref().unwrap_or("")
}

fn is_day(p: &Period) -> Option<bool> {
    p.isDaytime.0
}

fn start(p: &Period) -> Option<&str> {
    p.startTime.0.as_deref()
}

pub fn nws_period_date(period: &Period) -> Option<&str> {
    start(period).and_then(|s| s.get(0..10))
}

pub fn nws_daily_precipitation_probability(forecast_periods: &[Period], hourly_periods: &[Period], date: &str) -> f64 {
    forecast_periods
        .iter()
        .chain(hourly_periods.iter())
        .filter(|period| nws_period_date(period) == Some(date))
        .filter_map(|period| period.probabilityOfPrecipitation.0.value.0)
        .fold(0.0, f64::max)
}

pub fn nws_hourly_min_temperature_for_date(hourly_periods: &[Period], date: &str) -> Option<f64> {
    hourly_periods
        .iter()
        .filter(|period| nws_period_date(period) == Some(date))
        .filter_map(|period| period.temperature.0)
        .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
}

pub fn nws_alerts_for_date(features: &[Feature], date: &str) -> Vec<String> {
    let mut alerts = Vec::new();
    for feature in features {
        let Some(crate::types::Obj(properties)) = &feature.properties else { continue };
        let Some(event) = properties.event.0.as_deref().filter(|event| !event.trim().is_empty()) else { continue };
        // `get("onset").or_else(get("effective"))` in the core: a present-but-non-string onset still wins.
        let start_date = properties.onset.present().or_else(|| properties.effective.present()).and_then(|v| v.0.as_deref()).and_then(|value| value.get(0..10));
        let end_date = properties.ends.present().or_else(|| properties.expires.present()).and_then(|v| v.0.as_deref()).and_then(|value| value.get(0..10));
        let overlaps = match (start_date, end_date) {
            (Some(start), Some(end)) => start <= date && date <= end,
            (Some(start), None) => start == date,
            (None, Some(end)) => date <= end,
            (None, None) => false,
        };
        if overlaps && !alerts.iter().any(|existing| existing == event) {
            alerts.push(event.to_string());
        }
    }
    alerts
}

fn nws_period_hour(period: &Period) -> Option<i32> {
    start(period)
        .and_then(|s| s.get(11..13))
        .and_then(|h| h.parse::<i32>().ok())
}

pub fn nws_morning_transition_for_date(periods: &[Period], date: &str, day_code: i32) -> Option<(i32, String)> {
    let morning: Vec<&Period> = periods.iter()
        .filter(|p| is_day(p) == Some(true))
        .filter(|p| nws_period_date(p) == Some(date))
        .filter(|p| nws_period_hour(p).map(|hour| (5..12).contains(&hour)).unwrap_or(false))
        .collect();
    let first = morning.first().copied()?;
    let morning_code = weather_code_from_nws(short(first));
    if morning_code == day_code {
        return None;
    }
    let until = morning.iter().skip(1)
        .find(|p| weather_code_from_nws(short(p)) != morning_code)
        .and_then(|p| start(p))?;
    Some((morning_code, until.to_string()))
}

pub fn nws_hourly_code_for_date(periods: &[Period], date: &str, daytime: bool, target_hour: i32) -> Option<i32> {
    periods.iter()
        .filter(|p| is_day(p) == Some(daytime))
        .filter(|p| nws_period_date(p) == Some(date))
        .filter_map(|p| Some((p, nws_period_hour(p)?)))
        .min_by_key(|(_, hour)| (hour - target_hour).abs())
        .map(|(p, _)| weather_code_from_nws(short(p)))
}

/// `true` when `now` lies in `[startTime, endTime)` of the period.
fn covers(p: &Period, now: i64) -> bool {
    let start = start(p).and_then(parse_rfc3339);
    let end = p.endTime.0.as_deref().and_then(parse_rfc3339);
    match (start, end) {
        (Some(start), Some(end)) => now >= start && now < end,
        _ => false,
    }
}

/// The normalised forecast (same JSON the core's `/api/weather/forecast` produced), or `None` when the
/// forecast has no daytime periods (the core then answered from its stale cache or with a 502).
pub fn build_forecast(points: &Points, periods: &[Period], hourly_periods: &[Period], active_alerts: &[Feature], now: i64) -> Option<Value> {
    let mut dates = Vec::new();
    let mut highs = Vec::new();
    let mut lows = Vec::new();
    let mut rain = Vec::new();
    let mut codes = Vec::new();
    let mut day_codes = Vec::new();
    let mut night_codes = Vec::new();
    let mut morning_codes: Vec<Option<i32>> = Vec::new();
    let mut morning_untils: Vec<Option<String>> = Vec::new();
    let mut winds = Vec::new();
    let mut alerts: Vec<Vec<String>> = Vec::new();
    for p in periods.iter().filter(|p| is_day(p).unwrap_or(false)).take(7) {
        let date = start(p).and_then(|s| s.get(0..10)).unwrap_or("").to_string();
        dates.push(date.clone());
        highs.push(p.temperature.0.unwrap_or(0.0));
        let summary_code = weather_code_from_nws(short(p));
        // Prefer the hourly condition nearest midday. This prevents
        // a short morning-only condition such as "Patchy Fog"
        // from becoming the icon for the whole daytime forecast.
        let day_code = nws_hourly_code_for_date(hourly_periods, &date, true, 12).unwrap_or(summary_code);
        let morning = nws_morning_transition_for_date(hourly_periods, &date, day_code);
        let night_summary = periods.iter()
            .find(|n| !is_day(n).unwrap_or(true) && nws_period_date(n) == Some(date.as_str()))
            .map(|n| weather_code_from_nws(short(n)))
            .unwrap_or(summary_code);
        let night_code = nws_hourly_code_for_date(hourly_periods, &date, false, 22).unwrap_or(night_summary);
        codes.push(day_code);
        day_codes.push(day_code);
        night_codes.push(night_code);
        morning_codes.push(morning.as_ref().map(|(code, _)| *code));
        morning_untils.push(morning.map(|(_, until)| until));
        rain.push(nws_daily_precipitation_probability(periods, hourly_periods, &date));
        winds.push(nws_wind_speed(p.windSpeed.0.as_deref().unwrap_or("")));
        alerts.push(nws_alerts_for_date(active_alerts, &date));
        let low = periods.iter()
            .find(|n| !is_day(n).unwrap_or(true) && nws_period_date(n) == Some(date.as_str()))
            .and_then(|n| n.temperature.0)
            .or_else(|| nws_hourly_min_temperature_for_date(hourly_periods, &date))
            .unwrap_or_else(|| highs.last().copied().unwrap_or(0.0));
        lows.push(low);
    }
    if dates.is_empty() {
        return None;
    }
    // The NWS 12-hour forecast period temperature is the period's high/low, not the temperature right
    // now. Use the hourly forecast for the live current reading and only fall back to the broader period
    // if hourly data is unavailable.
    let current = hourly_periods.iter().find(|p| covers(p, now))
        .or_else(|| periods.iter().find(|p| covers(p, now)))
        .or_else(|| periods.iter().find(|p| is_day(p) == Some(true)));
    let current_temp = current.and_then(|p| p.temperature.0).unwrap_or(highs[0]);
    let current_code = current.map(|p| weather_code_from_nws(short(p))).unwrap_or(codes[0]);
    let current_wind = current.map(|p| nws_wind_speed(p.windSpeed.0.as_deref().unwrap_or(""))).unwrap_or(winds[0]);
    let current_is_daytime = current.and_then(|p| p.isDaytime.0).unwrap_or(true);
    Some(json!({
        "source": "noaa_nws",
        "timezone": points.properties.0.timeZone.0.as_deref().unwrap_or("America/New_York"),
        "daily": {
            "time": dates,
            "temperature_2m_max": highs,
            "temperature_2m_min": lows,
            "precipitation_probability_max": rain,
            "weather_code": codes,
            "weather_code_day": day_codes,
            "weather_code_night": night_codes,
            "weather_code_morning": morning_codes,
            "weather_morning_until": morning_untils,
            "wind_speed": winds,
            "weather_alerts": alerts
        },
        "current_weather": {
            "temperature": current_temp,
            "weathercode": current_code,
            "windspeed": current_wind,
            "is_daytime": current_is_daytime
        },
        "weather_meta": { "fetched_at": format_utc(now), "stale": false }
    }))
}

/// `https://api.weather.gov/gridpoints/{office}/{x},{y}/forecast[/hourly]` → `(office, x, y)`.
/// Anything else (another host, path, or odd characters) is refused: the provider can only reach the
/// URL shapes its signed manifest declares anyway.
pub fn grid_from_url(url: &str, hourly: bool) -> Option<(String, String, String)> {
    let rest = url.strip_prefix("https://api.weather.gov/gridpoints/")?;
    let rest = if hourly { rest.strip_suffix("/forecast/hourly")? } else { rest.strip_suffix("/forecast")? };
    let (office, xy) = rest.split_once('/')?;
    let (x, y) = xy.split_once(',')?;
    let office_ok = (2..=4).contains(&office.len()) && office.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    let num_ok = |s: &str| (1..=4).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    (office_ok && num_ok(x) && num_ok(y)).then(|| (office.to_string(), x.to_string(), y.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ps(v: Vec<Value>) -> Vec<Period> {
        v.into_iter().map(|x| serde_json::from_value(x).unwrap()).collect()
    }
    fn fs(v: Vec<Value>) -> Vec<Feature> {
        v.into_iter().map(|x| serde_json::from_value(x).unwrap()).collect()
    }

    // The core's unit tests for these helpers, moved with the code.
    #[test]
    fn weather_alerts_are_assigned_to_each_overlapping_forecast_day() {
        let alerts = fs(vec![
            json!({"properties":{"event":"Snow Squall Warning","onset":"2026-10-08T12:00:00-04:00","ends":"2026-10-09T01:00:00-04:00"}}),
            json!({"properties":{"event":"Tornado Warning","onset":"2026-10-09T10:00:00-04:00","ends":"2026-10-09T11:00:00-04:00"}}),
            json!({"properties":{"event":"Snow Squall Warning","onset":"2026-10-08T12:00:00-04:00","ends":"2026-10-09T01:00:00-04:00"}}),
        ]);
        assert_eq!(nws_alerts_for_date(&alerts, "2026-10-08"), vec!["Snow Squall Warning"]);
        assert_eq!(nws_alerts_for_date(&alerts, "2026-10-09"), vec!["Snow Squall Warning", "Tornado Warning"]);
        assert!(nws_alerts_for_date(&alerts, "2026-10-10").is_empty());
    }

    #[test]
    fn weather_daily_precipitation_uses_full_day_maximum() {
        let forecast = ps(vec![
            json!({"startTime":"2026-10-08T06:00:00-04:00","probabilityOfPrecipitation":{"value":20}}),
            json!({"startTime":"2026-10-08T18:00:00-04:00","probabilityOfPrecipitation":{"value":45}}),
        ]);
        let hourly = ps(vec![json!({"startTime":"2026-10-08T13:00:00-04:00","temperature":65,"probabilityOfPrecipitation":{"value":70}})]);
        assert_eq!(nws_daily_precipitation_probability(&forecast, &hourly, "2026-10-08"), 70.0);
    }

    #[test]
    fn weather_low_fallback_uses_hourly_minimum_when_night_period_is_missing() {
        let hourly = ps(vec![
            json!({"startTime":"2026-10-08T01:00:00-04:00","temperature":44}),
            json!({"startTime":"2026-10-08T05:00:00-04:00","temperature":41}),
            json!({"startTime":"2026-10-08T13:00:00-04:00","temperature":65}),
        ]);
        assert_eq!(nws_hourly_min_temperature_for_date(&hourly, "2026-10-08"), Some(41.0));
    }

    #[test]
    fn nws_daily_code_uses_the_prevailing_clause() {
        assert_eq!(weather_code_from_nws("Patchy Fog then Partly Sunny"), 2);
        assert_eq!(weather_code_from_nws("Mostly Cloudy then Mostly Sunny"), 1);
        assert_eq!(weather_code_from_nws("Fog"), 45);
    }

    #[test]
    fn nws_hourly_code_uses_midday_for_day_icon() {
        let periods = ps(vec![
            json!({"startTime":"2026-09-29T06:00:00-04:00","isDaytime":true,"shortForecast":"Patchy Fog"}),
            json!({"startTime":"2026-09-29T08:00:00-04:00","isDaytime":true,"shortForecast":"Partly Sunny"}),
            json!({"startTime":"2026-09-29T12:00:00-04:00","isDaytime":true,"shortForecast":"Partly Sunny"}),
            json!({"startTime":"2026-09-29T22:00:00-04:00","isDaytime":false,"shortForecast":"Partly Cloudy"}),
        ]);
        assert_eq!(nws_hourly_code_for_date(&periods, "2026-09-29", true, 12), Some(2));
        assert_eq!(nws_hourly_code_for_date(&periods, "2026-09-29", false, 22), Some(2));
        assert_eq!(nws_morning_transition_for_date(&periods, "2026-09-29", 2), Some((45, "2026-09-29T08:00:00-04:00".to_string())));
    }

    #[test]
    fn grid_urls_are_parsed_strictly() {
        assert_eq!(grid_from_url("https://api.weather.gov/gridpoints/OKX/33,42/forecast", false), Some(("OKX".into(), "33".into(), "42".into())));
        assert_eq!(grid_from_url("https://api.weather.gov/gridpoints/OKX/33,42/forecast/hourly", true), Some(("OKX".into(), "33".into(), "42".into())));
        for bad in [
            "https://api.weather.gov/gridpoints/OKX/33,42/forecast/hourly",
            "http://api.weather.gov/gridpoints/OKX/33,42/forecast",
            "https://evil.example/gridpoints/OKX/33,42/forecast",
            "https://api.weather.gov/gridpoints/../33,42/forecast",
            "https://api.weather.gov/gridpoints/OKX/33/forecast",
            "https://api.weather.gov/gridpoints/okx/33,42/forecast",
            "https://api.weather.gov/gridpoints/OKX/33,42a/forecast",
        ] {
            assert_eq!(grid_from_url(bad, false), None, "{bad}");
        }
    }
}

#[cfg(test)]
mod leniency {
    use super::*;
    use crate::types::Periods;

    /// Values of unexpected JSON types read as "absent" (like `as_str()`/`as_f64()` in the core) instead of
    /// failing the whole payload.
    #[test]
    fn odd_types_are_absent_not_fatal() {
        let p: Periods = serde_json::from_value(json!({"properties": {"periods": [
            7, "x", null,
            {"startTime": 5, "isDaytime": "yes", "temperature": "61", "windSpeed": 10, "shortForecast": ["Sunny"], "probabilityOfPrecipitation": 3},
            {"startTime": "2026-10-08T06:00:00-04:00", "isDaytime": true, "temperature": 61, "probabilityOfPrecipitation": {"value": null}, "extra": {"deep": [1, {"a": 2}]}}
        ]}})).unwrap();
        let periods: Vec<Period> = p.properties.0.periods.0.unwrap().into_iter().map(|o| o.0).collect();
        assert_eq!(periods.len(), 5);
        assert_eq!(periods[3].startTime.0, None);
        assert_eq!(periods[3].isDaytime.0, None);
        assert_eq!(periods[3].temperature.0, None);
        assert_eq!(periods[3].shortForecast.0, None);
        assert_eq!(periods[4].temperature.0, Some(61.0));
        assert_eq!(periods[4].isDaytime.0, Some(true));
        let f: Vec<Feature> = serde_json::from_value(json!([
            {"properties": "nope"}, {"properties": null}, {},
            {"properties": {"event": "Flood Watch", "onset": 5, "effective": "2026-10-08T00:00:00-04:00"}}
        ])).unwrap();
        // A non-string `onset` still shadows `effective` (the core's `get().or_else()`): no start date.
        assert_eq!(nws_alerts_for_date(&f, "2026-10-08"), Vec::<String>::new());
        let f: Vec<Feature> = serde_json::from_value(json!([{"properties": {"event": "Flood Watch", "effective": "2026-10-08T00:00:00-04:00"}}])).unwrap();
        assert_eq!(nws_alerts_for_date(&f, "2026-10-08"), vec!["Flood Watch"]);
    }
}
