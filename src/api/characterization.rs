//! Characterization (golden) tests for the weather compatibility routes (weather
//! itself is the `screentra.weather` add-on since Phase 3), traffic and
//! RTSP/camera features.  They run offline: traffic uses its no-network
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
//
// Phase 3: weather is the bundled `screentra.weather` add-on.  The full forecast golden (fresh / cached /
// stale / 502 / validation) is reproduced end to end -- compatibility route mapping, gateway, sandboxed
// helper, the add-on's WASM provider -- by `addon_runtime::tests::weather_tests`; the NWS text helpers by
// the provider crate's own tests (`addon-packages/screentra-weather/provider`).  What stays here are the
// paths the compatibility routes answer themselves, against the same goldens.

fn weather_query(lat: &str, lon: &str) -> axum::extract::Query<HashMap<String, String>> {
    let mut params = HashMap::new();
    params.insert("lat".to_string(), lat.to_string());
    params.insert("lon".to_string(), lon.to_string());
    axum::extract::Query(params)
}

fn golden_value(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(format!("{name}.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[tokio::test]
async fn golden_weather_forecast_validation_via_compat_route() {
    use crate::weather_compat::forecast;
    let missing = forecast(axum::extract::Query(HashMap::new())).await.err().unwrap();
    let range = forecast(weather_query("91", "0")).await.err().unwrap();
    let bad_lon = forecast(weather_query("10", "abc")).await.err().unwrap();
    let golden = golden_value("weather_forecast_nws");
    assert_eq!(json!([missing.0.as_u16(), missing.1]), golden["missing_lat"]);
    assert_eq!(json!([range.0.as_u16(), range.1]), golden["out_of_range"]);
    assert_eq!(json!([bad_lon.0.as_u16(), bad_lon.1]), golden["invalid_lon"]);
    // With the runtime off (the unit-test default) a valid request is a clear 503, not a panic or a 404.
    let off = forecast(weather_query("35.1234", "-97.4321")).await.err().unwrap();
    assert_eq!(off.0.as_u16(), 503);
}

#[tokio::test]
async fn golden_weather_location_lookup_validation_only() {
    // Only the validation paths: the happy path is covered by the add-on's tests.
    let missing = crate::weather_compat::lookup(axum::extract::Query(HashMap::new())).await.err().unwrap();
    let mut long = HashMap::new();
    long.insert("q".to_string(), "x".repeat(101));
    let too_long = crate::weather_compat::lookup(axum::extract::Query(long)).await.err().unwrap();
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
