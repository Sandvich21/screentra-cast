//! Characterization (golden) tests for the built-in weather, traffic and
//! RTSP/camera features.  They run offline: weather shells out to `curl`, so a
//! fake `curl` on PATH serves canned NWS payloads; traffic uses its no-network
//! response paths; camera uses pure helpers plus an in-memory layout round
//! trip.  Goldens live in `tests/golden/`.

use super::*;
use crate::golden::{assert_golden, mask};
use crate::models::{Widget, WidgetType};
use serde_json::{json, Value};

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    crate::PROCESS_ENV_TEST_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Restores an environment variable when dropped.
struct EnvRestore(&'static str, Option<std::ffi::OsString>);
impl EnvRestore {
    fn capture(name: &'static str) -> Self {
        Self(name, std::env::var_os(name))
    }
}
impl Drop for EnvRestore {
    fn drop(&mut self) {
        unsafe {
            match &self.1 {
                Some(value) => std::env::set_var(self.0, value),
                None => std::env::remove_var(self.0),
            }
        }
    }
}

// ---------------------------------------------------------------- weather --

fn nws_period(start: &str, day: bool, temp: i64, wind: &str, short: &str, pop: Option<i64>) -> Value {
    json!({
        "startTime": start,
        "endTime": start,
        "isDaytime": day,
        "temperature": temp,
        "windSpeed": wind,
        "shortForecast": short,
        "probabilityOfPrecipitation": {"value": pop}
    })
}

fn write_nws_fixtures(dir: &std::path::Path) {
    let points = json!({"properties": {
        "forecast": "https://api.weather.gov/gridpoints/TST/10,10/forecast",
        "forecastHourly": "https://api.weather.gov/gridpoints/TST/10,10/forecast/hourly",
        "timeZone": "America/Chicago"
    }});
    let forecast = json!({"properties": {"periods": [
        nws_period("2020-03-02T06:00:00-06:00", true, 61, "5 to 15 mph", "Patchy Fog then Partly Sunny", Some(20)),
        nws_period("2020-03-02T18:00:00-06:00", false, 44, "10 mph", "Chance Showers And Thunderstorms", Some(40)),
        nws_period("2020-03-03T06:00:00-06:00", true, 66, "15 mph", "Mostly Sunny", None),
        nws_period("2020-03-03T18:00:00-06:00", false, 48, "5 mph", "Clear", Some(0)),
        nws_period("2020-03-04T06:00:00-06:00", true, 58, "20 to 25 mph", "Rain And Snow Showers", Some(70))
    ]}});
    let hourly = json!({"properties": {"periods": [
        nws_period("2020-03-02T07:00:00-06:00", true, 50, "5 mph", "Patchy Fog", Some(10)),
        nws_period("2020-03-02T09:00:00-06:00", true, 53, "5 mph", "Patchy Fog", Some(10)),
        nws_period("2020-03-02T11:00:00-06:00", true, 58, "8 mph", "Partly Sunny", Some(15)),
        nws_period("2020-03-02T12:00:00-06:00", true, 60, "9 mph", "Partly Sunny", Some(25)),
        nws_period("2020-03-02T15:00:00-06:00", true, 61, "10 mph", "Sunny", Some(5)),
        nws_period("2020-03-02T22:00:00-06:00", false, 44, "10 mph", "Chance Showers", Some(30)),
        nws_period("2020-03-04T13:00:00-06:00", true, 55, "20 mph", "Light Snow", Some(70)),
        nws_period("2020-03-04T23:00:00-06:00", false, 40, "10 mph", "Cloudy", Some(20))
    ]}});
    let alerts = json!({"features": [
        {"properties": {"event": "Dense Fog Advisory", "onset": "2020-03-02T05:00:00-06:00", "ends": "2020-03-02T10:00:00-06:00"}},
        {"properties": {"event": "Flood Watch", "effective": "2020-03-03T00:00:00-06:00", "expires": "2020-03-04T12:00:00-06:00"}},
        {"properties": {"event": "Flood Watch", "onset": "2020-03-03T01:00:00-06:00", "ends": "2020-03-03T02:00:00-06:00"}},
        {"properties": {"event": "  ", "onset": "2020-03-02T01:00:00-06:00", "ends": "2020-03-05T02:00:00-06:00"}},
        {"properties": {"event": "No Dates"}}
    ]});
    for (name, value) in [
        ("points.json", points),
        ("forecast.json", forecast),
        ("hourly.json", hourly),
        ("alerts.json", alerts),
    ] {
        std::fs::write(dir.join(name), serde_json::to_vec(&value).unwrap()).unwrap();
    }
}

/// Writes a fake `curl` into `dir`.  With `serve == false` it fails like
/// `curl -f` on an HTTP error (exit 22).  Real network is never reachable.
fn write_fake_curl(dir: &std::path::Path, serve: bool) {
    use std::os::unix::fs::PermissionsExt;
    let d = dir.display();
    let body = if serve {
        format!(
            "#!/bin/sh\nurl=\"\"\nfor a in \"$@\"; do url=\"$a\"; done\ncase \"$url\" in\n  https://api.weather.gov/points/*) /bin/cat {d}/points.json ;;\n  */forecast/hourly) /bin/cat {d}/hourly.json ;;\n  */forecast) /bin/cat {d}/forecast.json ;;\n  https://api.weather.gov/alerts/active*) /bin/cat {d}/alerts.json ;;\n  *) exit 22 ;;\nesac\n"
        )
    } else {
        "#!/bin/sh\nexit 22\n".to_string()
    };
    let path = dir.join("curl");
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn weather_query(lat: &str, lon: &str) -> axum::extract::Query<HashMap<String, String>> {
    let mut params = HashMap::new();
    params.insert("lat".to_string(), lat.to_string());
    params.insert("lon".to_string(), lon.to_string());
    axum::extract::Query(params)
}

#[tokio::test]
async fn golden_weather_forecast_from_canned_nws_then_stale_then_error() {
    let _guard = env_lock();
    let _path = EnvRestore::capture("PATH");
    let dir = std::env::temp_dir().join(format!("screentra-golden-weather-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    write_nws_fixtures(&dir);
    write_fake_curl(&dir, true);
    let original_path = std::env::var("PATH").unwrap_or_default();
    unsafe { std::env::set_var("PATH", format!("{}:{original_path}", dir.display())) };

    // 1. Fresh fetch through the NWS transform.
    let AxumJson(mut fresh) = weather_forecast(weather_query("35.1234", "-97.4321"))
        .await
        .expect("fresh weather");
    mask(&mut fresh, "/weather_meta/fetched_at");

    // 2. Within the cache TTL the cached value is returned unchanged even if
    //    the provider now fails.
    write_fake_curl(&dir, false);
    let AxumJson(mut cached) = weather_forecast(weather_query("35.1234", "-97.4321"))
        .await
        .expect("cached weather");
    mask(&mut cached, "/weather_meta/fetched_at");

    // 3. Past the TTL with a failing provider: stale cached value.
    {
        let mut cache = weather_cache().lock().unwrap();
        let entry = cache.get_mut(&weather_cache_key(35.1234, -97.4321)).unwrap();
        entry.stored_at = Instant::now()
            .checked_sub(WEATHER_CACHE_TTL + Duration::from_secs(5))
            .expect("monotonic clock is far enough from its origin");
    }
    let AxumJson(mut stale) = weather_forecast(weather_query("35.1234", "-97.4321"))
        .await
        .expect("stale weather");
    mask(&mut stale, "/weather_meta/fetched_at");

    // 4. Never cached + failing provider: 502.
    let uncached = weather_forecast(weather_query("12.3456", "-45.6789")).await;
    let (status, message) = uncached.err().expect("provider failure");

    // 5. Validation errors.
    let missing = weather_forecast(axum::extract::Query(HashMap::new())).await.err().unwrap();
    let range = weather_forecast(weather_query("91", "0")).await.err().unwrap();
    let bad_lon = weather_forecast(weather_query("10", "abc")).await.err().unwrap();

    let _ = std::fs::remove_dir_all(&dir);
    assert_golden(
        "weather_forecast_nws",
        &json!({
            "fresh": fresh,
            "cached_within_ttl_equals_fresh": cached == fresh,
            "stale": stale,
            "uncached_failure": [status.as_u16(), message],
            "missing_lat": [missing.0.as_u16(), missing.1],
            "out_of_range": [range.0.as_u16(), range.1],
            "invalid_lon": [bad_lon.0.as_u16(), bad_lon.1],
        }),
    );
}

#[test]
fn golden_nws_text_helpers() {
    let phrases = [
        "Sunny",
        "Mostly Sunny",
        "Partly Sunny",
        "Patchy Fog then Partly Sunny",
        "Chance Showers And Thunderstorms",
        "Light Snow",
        "Rain And Snow Showers",
        "Freezing Rain",
        "Drizzle",
        "Mostly Cloudy",
        "Clear",
        "Something Unknown",
    ];
    let codes: Vec<Value> = phrases
        .iter()
        .map(|text| json!([text, weather_code_from_nws(text)]))
        .collect();
    let winds: Vec<Value> = ["5 mph", "5 to 15 mph", "10 to 20 mph with gusts as high as 35 mph", "Calm", ""]
        .iter()
        .map(|text| json!([text, nws_wind_speed(text)]))
        .collect();
    assert_golden("weather_nws_text_helpers", &json!({"codes": codes, "winds": winds}));
}

#[tokio::test]
async fn golden_weather_location_lookup_validation_only() {
    // Only the validation paths: the happy path needs a live geocoder.
    let missing = weather_location_lookup(axum::extract::Query(HashMap::new())).await.err().unwrap();
    let mut long = HashMap::new();
    long.insert("q".to_string(), "x".repeat(101));
    let too_long = weather_location_lookup(axum::extract::Query(long)).await.err().unwrap();
    assert_golden(
        "weather_lookup_validation",
        &json!({"missing": [missing.0.as_u16(), missing.1], "too_long": [too_long.0.as_u16(), too_long.1]}),
    );
}

// ---------------------------------------------------------------- traffic --

fn params(pairs: &[(&str, &str)]) -> Query<HashMap<String, String>> {
    Query(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
}

#[tokio::test]
async fn golden_traffic_events_no_network_paths() {
    let _guard = env_lock();
    let _a = EnvRestore::capture("PENNDOT_RCRS_USERNAME");
    let _b = EnvRestore::capture("PENNDOT_RCRS_PASSWORD");
    let _c = EnvRestore::capture("TRAFFIC_511NY_API_KEY");
    unsafe {
        std::env::remove_var("PENNDOT_RCRS_USERNAME");
        std::env::remove_var("PENNDOT_RCRS_PASSWORD");
        std::env::remove_var("TRAFFIC_511NY_API_KEY");
    }
    let AxumJson(mut unsupported) = traffic_events(params(&[("lat", "0"), ("lon", "0"), ("radius_miles", "500")]))
        .await
        .expect("unsupported region");
    mask(&mut unsupported, "/fetched_at");
    let AxumJson(mut new_york) = traffic_events(params(&[("lat", "40.7128"), ("lon", "-74.0060")]))
        .await
        .expect("new york unconfigured");
    mask(&mut new_york, "/fetched_at");
    let missing = traffic_events(params(&[("lon", "1")])).await.err().unwrap();
    let range = traffic_events(params(&[("lat", "100"), ("lon", "1")])).await.err().unwrap();
    assert_golden(
        "traffic_events_no_network",
        &json!({
            "unsupported_region_radius_clamped": unsupported,
            "new_york_without_key": new_york,
            "missing_lat": [missing.0.as_u16(), missing.1],
            "out_of_range": [range.0.as_u16(), range.1],
        }),
    );
}

#[tokio::test]
async fn golden_traffic_map_image_unconfigured_and_validation() {
    let _guard = env_lock();
    let _key = EnvRestore::capture("GOOGLE_MAPS_STATIC_API_KEY");
    unsafe { std::env::remove_var("GOOGLE_MAPS_STATIC_API_KEY") };
    let unconfigured = traffic_map_image(params(&[("lat", "40"), ("lon", "-75")])).await.err().unwrap();
    let missing = traffic_map_image(params(&[("lon", "-75")])).await.err().unwrap();
    let range = traffic_map_image(params(&[("lat", "200"), ("lon", "-75")])).await.err().unwrap();
    assert_golden(
        "traffic_map_image_validation",
        &json!({
            "unconfigured": [unconfigured.0.as_u16(), unconfigured.1],
            "missing_lat": [missing.0.as_u16(), missing.1],
            "out_of_range": [range.0.as_u16(), range.1],
        }),
    );
}

// ----------------------------------------------------------------- camera --

fn widget(id: &str, widget_type: WidgetType, props: Value) -> Widget {
    Widget { id: id.to_string(), widget_type, x: 0.1, y: 0.2, w: 0.5, h: 0.25, z: 3, props }
}

fn camera_layout(widgets: Vec<Widget>) -> Layout {
    Layout {
        id: "layout-golden".to_string(),
        name: "Golden".to_string(),
        widgets,
        interactive: false,
        canvas_orientation: "landscape".to_string(),
        folder_id: None,
        page_type: "single".to_string(),
        timing_mode: "global".to_string(),
        duration: 10,
        shuffle: false,
        items: vec![],
        created_at: String::new(),
        updated_at: String::new(),
    }
}

#[test]
fn golden_camera_redaction_and_preservation() {
    let rtsp = |url: Option<&str>| {
        let mut props = json!({"_addon_type": "rtsp-stream", "output_fps": 10, "label": "Dock"});
        if let Some(url) = url {
            props["stream_url"] = json!(url);
        }
        props
    };
    let mut layout = camera_layout(vec![
        widget("cam-rtsp", WidgetType::Camera, rtsp(Some("rtsp://user:secret@10.0.0.5/stream1"))),
        widget("cam-local", WidgetType::Camera, json!({"stream_url": "keep-me", "facing": "user"})),
        widget("text", WidgetType::Text, json!({"stream_url": "also-kept", "_addon_type": "rtsp-stream"})),
    ]);
    let stored = layout.clone();
    redact_camera_stream_sources(&mut layout);
    let redacted = serde_json::to_value(&layout.widgets).unwrap();

    // Preservation: an incoming save with a blank/missing stream_url gets the
    // stored URL back; an explicit new URL wins; other widgets are untouched.
    let mut incoming_missing = camera_layout(vec![widget("cam-rtsp", WidgetType::Camera, rtsp(None))]);
    preserve_camera_stream_sources(&stored, &mut incoming_missing);
    let mut incoming_blank = camera_layout(vec![widget("cam-rtsp", WidgetType::Camera, rtsp(Some("  ")))]);
    preserve_camera_stream_sources(&stored, &mut incoming_blank);
    let mut incoming_new = camera_layout(vec![widget("cam-rtsp", WidgetType::Camera, rtsp(Some("rtsp://new/stream")))]);
    preserve_camera_stream_sources(&stored, &mut incoming_new);
    let mut incoming_other_id = camera_layout(vec![widget("cam-other", WidgetType::Camera, rtsp(None))]);
    preserve_camera_stream_sources(&stored, &mut incoming_other_id);
    let mut incoming_wrong_type = camera_layout(vec![widget("cam-rtsp", WidgetType::Text, json!({}))]);
    preserve_camera_stream_sources(&stored, &mut incoming_wrong_type);

    assert_golden(
        "camera_redaction_preservation",
        &json!({
            "redacted_widgets": redacted,
            "preserved_when_missing": serde_json::to_value(&incoming_missing.widgets).unwrap(),
            "preserved_when_blank": serde_json::to_value(&incoming_blank.widgets).unwrap(),
            "new_url_wins": serde_json::to_value(&incoming_new.widgets).unwrap(),
            "other_id_untouched": serde_json::to_value(&incoming_other_id.widgets).unwrap(),
            "wrong_type_untouched": serde_json::to_value(&incoming_wrong_type.widgets).unwrap(),
        }),
    );
}

#[test]
fn golden_camera_stream_options_and_authorization_rule() {
    let cases = [
        json!({}),
        json!(null),
        json!({"output_fps": 0}),
        json!({"output_fps": 1, "frame_interpolation": true}),
        json!({"output_fps": 12, "output_width": 100, "frame_interpolation": true}),
        json!({"output_fps": 99, "output_width": 99999}),
        json!({"output_fps": "7", "output_width": 640.5}),
        json!({"frame_interpolation": true}),
    ];
    let rows: Vec<Value> = cases
        .iter()
        .map(|props| {
            let (fps, width, interpolate) = camera_stream_options(props);
            json!({"props": props, "fps": fps, "width": width, "interpolate": interpolate})
        })
        .collect();
    assert_golden(
        "camera_stream_options",
        &json!({
            "options": rows,
            "layout_assigned": [
                camera_stream_layout_is_assigned(Some("a"), "a"),
                camera_stream_layout_is_assigned(Some("a"), "b"),
                camera_stream_layout_is_assigned(None, "a")
            ],
        }),
    );
}

/// The argv is spelled out literally (copied from the original in-line code
/// in `camera_stream_mjpeg`) rather than via a golden file, so this also
/// proves the helper extraction changed nothing.
#[test]
fn camera_ffmpeg_args_match_original_inline_argv() {
    let prefix = [
        "-nostdin", "-hide_banner", "-loglevel", "error", "-fflags", "nobuffer", "-flags",
        "low_delay", "-analyzeduration", "1000000", "-probesize", "1000000", "-rtsp_transport",
        "tcp", "-timeout", "10000000", "-i",
    ];
    let suffix = ["-q:v", "8", "-fps_mode", "vfr", "-f", "mpjpeg", "pipe:1"];
    let expected = |url: &str, filter: &str| -> Vec<String> {
        prefix
            .iter()
            .map(|s| s.to_string())
            .chain([url.to_string(), "-an".to_string(), "-vf".to_string(), filter.to_string()])
            .chain(suffix.iter().map(|s| s.to_string()))
            .collect()
    };
    assert_eq!(
        camera_ffmpeg_args("rtsp://cam/s", 5, 960, false),
        expected(
            "rtsp://cam/s",
            "fps=5,scale=960:-2:force_original_aspect_ratio=decrease"
        )
    );
    assert_eq!(
        camera_ffmpeg_args("rtsps://cam/s", 10, 640, true),
        expected(
            "rtsps://cam/s",
            "fps=5,scale=640:-2:force_original_aspect_ratio=decrease,minterpolate=fps=10:mi_mode=mci:mc_mode=aobmc:me_mode=bidir:vsbmc=1,format=yuv420p"
        )
    );
    assert_eq!(
        camera_ffmpeg_args("rtsp://cam/s", 2, 320, true),
        expected(
            "rtsp://cam/s",
            "fps=1,scale=320:-2:force_original_aspect_ratio=decrease,minterpolate=fps=2:mi_mode=mci:mc_mode=aobmc:me_mode=bidir:vsbmc=1,format=yuv420p"
        )
    );
}

// ----------------------------------------------- widget wire strings/DB ----

const WIRE_TYPES: &[(&str, &str)] = &[
    ("Text", "text"), ("Image", "image"), ("Video", "video"), ("Clock", "clock"),
    ("Countdown", "countdown"), ("Webpage", "webpage"), ("Rectangle", "rectangle"),
    ("DateTime", "datetime"), ("Calendar", "calendar"), ("Weather", "weather"),
    ("Camera", "camera"), ("Traffic", "traffic"), ("Music", "music"), ("Sound", "sound"),
    ("News", "news"), ("Button", "button"), ("Dropdown", "dropdown"), ("Checkbox", "checkbox"),
    ("CheckboxList", "checkbox-list"), ("Radio", "radio"), ("Textbox", "textbox"),
    ("Keyboard", "keyboard"),
];

#[test]
fn golden_widget_type_wire_strings_and_layout_round_trip() {
    let mut wire = Vec::new();
    let mut widgets = Vec::new();
    for (index, (_, expected)) in WIRE_TYPES.iter().enumerate() {
        let parsed: WidgetType = serde_json::from_value(json!(expected)).expect("known wire string");
        let serialized = serde_json::to_value(&parsed).unwrap();
        assert_eq!(serialized, json!(expected), "serde wire string for {expected}");
        // The `type` alias is accepted on input.
        let aliased: Widget = serde_json::from_value(json!({
            "id": "w", "type": expected, "x": 0.0, "y": 0.0, "w": 1.0, "h": 1.0, "z": 0, "props": {}
        }))
        .expect("`type` alias");
        assert_eq!(aliased.widget_type, parsed);
        wire.push(json!([expected, serialized]));
        let props = match *expected {
            "weather" => json!({"latitude": 40.7, "longitude": -74.0, "units": "imperial", "preset_id": "p1"}),
            "traffic" => json!({"latitude": 40.7, "longitude": -74.0, "radius_miles": 10, "show_map": true}),
            "camera" => json!({"_addon_type": "rtsp-stream", "stream_url": "rtsp://cam/stream", "output_fps": 8}),
            _ => json!({"k": expected}),
        };
        widgets.push(widget(&format!("w{index}"), parsed, props));
    }
    // The db layer maps the serialized string back to the same variant.
    let db_pairs: Vec<Value> = WIRE_TYPES
        .iter()
        .map(|(_, wire)| {
            let ty = Database::widget_type_from_db_str(wire);
            json!([wire, serde_json::to_value(&ty).unwrap()])
        })
        .collect();
    let unknown_falls_back_to_text = serde_json::to_value(Database::widget_type_from_db_str("not-a-type")).unwrap();
    let hyphenless = serde_json::to_value(Database::widget_type_from_db_str("checkboxlist")).unwrap();

    // Real storage round trip through the in-memory SQLite backend.
    let db = Database::open(":memory:").expect("open in-memory database");
    let layout = camera_layout(widgets);
    db.save_layout(&layout).expect("save layout");
    let loaded = db.get_layout(&layout.id).expect("load layout").expect("layout exists");
    let mut loaded_widgets = serde_json::to_value(&loaded.widgets).unwrap();
    let mut original_widgets = serde_json::to_value(&layout.widgets).unwrap();
    for value in [&mut loaded_widgets, &mut original_widgets] {
        if let Some(items) = value.as_array_mut() {
            items.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        }
    }
    assert_eq!(loaded_widgets, original_widgets, "layout widgets survive save/load unchanged");

    assert_golden(
        "widget_type_wire_strings",
        &json!({
            "serde": wire,
            "db_str_to_variant": db_pairs,
            "unknown_db_str": unknown_falls_back_to_text,
            "checkboxlist_db_str": hyphenless,
            "round_trip_widgets": loaded_widgets,
        }),
    );
}

#[tokio::test]
async fn addon_data_channel_scaffold_has_no_channels_yet() {
    use axum::extract::Path;
    use axum::http::StatusCode;
    let (status, _) = super::get_addon_data_channel(Path(("weather".to_string(), "forecast".to_string())), axum::extract::RawQuery(None))
        .await
        .unwrap_err();
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = super::get_addon_data_channel(Path(("bad id!".to_string(), "forecast".to_string())), axum::extract::RawQuery(None))
        .await
        .unwrap_err();
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
