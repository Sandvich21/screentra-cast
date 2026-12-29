//! Characterization (golden) tests: widget wire strings and the layout round trip, plus (Phase 6, 0.1.12) what
//! replaced the removed weather/traffic/camera compatibility paths: the `410 Gone` legacy routes, the one-time
//! legacy camera widget migration, the refusal of new `stream_url`s and the raw image channel route.
//! Goldens live in `tests/golden/`.

use super::*;
use crate::golden::assert_golden;
use crate::models::{Widget, WidgetType};
use serde_json::{json, Value};

// ---------------------------------------------------------------- helpers --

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
        data_capture: None, interactive_theme: None, kind: "signage".into(), publish_at: None, expires_at: None,
    }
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

#[tokio::test]
async fn golden_widget_type_wire_strings_and_layout_round_trip() {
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
            let ty = crate::widget_registry::widget_type_from_wire(wire);
            json!([wire, serde_json::to_value(&ty).unwrap()])
        })
        .collect();
    let unknown_falls_back_to_text = serde_json::to_value(crate::widget_registry::widget_type_from_wire("not-a-type")).unwrap();
    let hyphenless = serde_json::to_value(crate::widget_registry::widget_type_from_wire("checkboxlist")).unwrap();

    // Real storage round trip through the PostgreSQL store.
    let db = crate::test_db::store().await;
    let layout = camera_layout(widgets);
    db.save_layout(&layout).await.expect("save layout");
    let loaded = db.get_layout(&layout.id).await.expect("load layout").expect("layout exists");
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
    let (status, _) = super::get_addon_data_channel(Path(("weather".to_string(), "forecast".to_string())), axum::extract::RawQuery(None), axum::http::HeaderMap::new())
        .await
        .unwrap_err();
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = super::get_addon_data_channel(Path(("bad id!".to_string(), "forecast".to_string())), axum::extract::RawQuery(None), axum::http::HeaderMap::new())
        .await
        .unwrap_err();
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ------------------------------------------------- Phase 6: removed routes --

#[tokio::test]
async fn legacy_routes_answer_410_with_their_replacement() {
    for (path, replacement) in [
        ("/api/weather/forecast", "/api/addons/screentra.weather/public/forecast"),
        ("/api/weather/lookup", "/api/addons/screentra.weather/public/lookup"),
        ("/api/traffic/events", "/api/addons/screentra.traffic/public/events"),
        ("/api/traffic/map.png", "/api/addons/screentra.traffic/public/map/image"),
    ] {
        let (status, body) = legacy_route_gone(format!("{path}?lat=1&lon=2").parse().unwrap()).await;
        assert_eq!(status, axum::http::StatusCode::GONE, "{path}");
        assert_eq!(body.0["replacement"], replacement);
        assert!(body.0["message"].as_str().unwrap().contains("removed in 0.1.12"));
    }
    let (status, body) = legacy_route_gone("/camera-stream.mjpeg?layout_id=l&widget_id=w".parse().unwrap()).await;
    assert_eq!(status, axum::http::StatusCode::GONE);
    assert!(body.0["replacement"].as_str().unwrap().contains("screentra.camera"));
}

#[test]
fn layouts_with_a_camera_stream_url_are_refused() {
    let ok = camera_layout(vec![widget("cam", WidgetType::Camera, json!({"addon_camera": "front", "fit": "cover"}))]);
    assert!(validate_layout_payload(&ok).is_ok());
    let blank = camera_layout(vec![widget("cam", WidgetType::Camera, json!({"stream_url": "  "}))]);
    assert!(validate_layout_payload(&blank).is_ok(), "an empty leftover is not a credential");
    let legacy = camera_layout(vec![widget("cam", WidgetType::Camera, json!({"_addon_type": "rtsp-stream", "stream_url": "rtsp://u:p@cam/s"}))]);
    let (status, message) = validate_layout_payload(&legacy).unwrap_err();
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
    assert!(message.contains("Camera add-on") && !message.contains("u:p"));
    // Only camera widgets: a text widget may hold any string.
    let text = camera_layout(vec![widget("t", WidgetType::Text, json!({"stream_url": "rtsp://x"}))]);
    assert!(validate_layout_payload(&text).is_ok());
    let usb = camera_layout(vec![widget("cam", WidgetType::Camera, json!({"capture_enabled": false}))]);
    assert!(validate_layout_payload(&usb).is_ok(), "existing USB widgets stay valid");
    let bad_rtsp = camera_layout(vec![widget("cam", WidgetType::Camera, json!({"source_type": "rtsp", "rtsp_url": "http://cam/live"}))]);
    assert!(validate_layout_payload(&bad_rtsp).is_err());
    let ok_rtsp = camera_layout(vec![widget("cam", WidgetType::Camera, json!({"source_type": "rtsp", "rtsp_url": "rtsp://cam.lan/live", "rtsp_transport": "tcp"}))]);
    assert!(validate_layout_payload(&ok_rtsp).is_ok());
}

#[test]
fn legacy_camera_widgets_are_migrated_once_or_refused_with_a_message() {
    use crate::addon_runtime::camera::CameraRegistry;
    let dir = std::env::temp_dir().join(format!("p6-cam-migration-{}-{}", std::process::id(), chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()));
    let reg = CameraRegistry::open(&dir);
    let mut layout = camera_layout(vec![
        widget("dock", WidgetType::Camera, json!({"_addon_type": "rtsp-stream", "stream_url": "rtsp://op%40x:s3cret@10.0.0.5:8554/live", "output_fps": 10, "output_width": 641, "fit": "contain"})),
        widget("bad", WidgetType::Camera, json!({"_addon_type": "rtsp-stream", "stream_url": "http://not-rtsp/cam"})),
        widget("empty", WidgetType::Camera, json!({"_addon_type": "rtsp-stream", "stream_url": ""})),
        widget("mirror", WidgetType::Camera, json!({"facing_mode": "user"})),
        widget("note", WidgetType::Text, json!({"stream_url": "rtsp://kept/as/text"})),
    ]);
    let report = addon_camera::convert_layout(&mut layout, &["client-b".into(), "client-a".into(), "client-a".into(), "bad id".into()], &reg);
    assert_eq!(report, addon_camera::LegacyCameraReport { layouts: 0, migrated: 1, refused: 2 });

    let dock = &layout.widgets[0].props;
    let id = addon_camera::legacy_camera_id("layout-golden", "dock");
    assert_eq!(dock["addon_camera"], json!(id));
    assert!(dock.get("stream_url").is_none() && dock.get("_addon_type").is_none());
    assert_eq!(dock["fit"], "contain", "display props are kept");
    let def = reg.get(&id).expect("camera definition");
    assert_eq!((def.scheme.as_str(), def.host.as_str(), def.port, def.path.as_str()), ("rtsp", "10.0.0.5", 8554, "/live"));
    assert_eq!((def.fps, def.width), (10, 640));
    assert_eq!(def.clients, vec!["client-a".to_string(), "client-b".to_string()], "granted to the layout's clients");
    assert_eq!(reg.credential(&id).as_deref(), Some("op@x:s3cret"));

    for (index, name) in [(1usize, "bad"), (2, "empty")] {
        let props = &layout.widgets[index].props;
        assert!(props.get("stream_url").is_none() && props.get("addon_camera").is_none(), "{name}");
        assert!(props["addon_camera_error"].as_str().unwrap().contains("Camera add-on"), "{name}");
    }
    let parked = dir.join("addon-secrets/screentra.camera/unmigrated").join(addon_camera::legacy_camera_id("layout-golden", "bad"));
    assert_eq!(std::fs::read_to_string(&parked).unwrap(), "http://not-rtsp/cam");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&parked).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(!layout.widgets[1].props["addon_camera_error"].as_str().unwrap().contains("not-rtsp"), "the URL is never in the layout");

    assert_eq!(layout.widgets[3].props, json!({"facing_mode": "user"}), "the local (browser) camera is not legacy");
    assert_eq!(layout.widgets[4].props, json!({"stream_url": "rtsp://kept/as/text"}));
    assert!(validate_layout_payload(&layout).is_ok(), "the migrated layout passes the new write rule");

    let before = serde_json::to_value(&layout.widgets).unwrap();
    assert_eq!(addon_camera::convert_layout(&mut layout, &[], &reg), addon_camera::LegacyCameraReport::default(), "idempotent");
    assert_eq!(serde_json::to_value(&layout.widgets).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn startup_migration_rewrites_stored_layouts_once() {
    use crate::addon_runtime::camera::CameraRegistry;
    let data = std::env::temp_dir().join(format!("p6-startup-migration-{}-{}", std::process::id(), chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()));
    let reg = CameraRegistry::open(&data);
    let db = crate::test_db::store().await;
    let mut layout = camera_layout(vec![widget("dock", WidgetType::Camera, json!({"_addon_type": "rtsp-stream", "stream_url": "rtsp://cam.local/s"}))]);
    layout.id = "layout-startup".into();
    db.save_layout(&layout).await.unwrap();
    let repository = ClientRepository::Postgres(db);
    let report = addon_camera::migrate_legacy_camera_widgets_into(&repository, &reg).await.unwrap();
    assert_eq!((report.layouts, report.migrated, report.refused), (1, 1, 0));
    let stored = repository.get_layout("layout-startup").await.unwrap().unwrap();
    assert!(stored.widgets[0].props.get("stream_url").is_none());
    let id = addon_camera::legacy_camera_id("layout-startup", "dock");
    assert_eq!(stored.widgets[0].props["addon_camera"], json!(id));
    assert_eq!(reg.get(&id).unwrap().host, "cam.local");
    let again = addon_camera::migrate_legacy_camera_widgets_into(&repository, &reg).await.unwrap();
    assert_eq!((again.layouts, again.migrated), (0, 0), "nothing left to migrate");
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test]
async fn startup_migration_normalizes_mixed_layout_geometry_text_and_clock() {
    let db = crate::test_db::store().await;
    let layout: Layout = serde_json::from_value(json!({
        "id": "rc-mixed", "name": "RC test",
        "widgets": [
            {"id": "w-clock", "widget_type": "clock", "x": 42.15, "y": 0.03, "w": 35.9, "h": 32.9, "z": 1, "props": {"format": "12h", "show_seconds": true}},
            {"id": "w-title", "widget_type": "text", "x": 0.03, "y": 0.03, "w": 0.6, "h": 0.14, "z": 2, "props": {"text": "Hello", "font_family": "Lobster"}},
            {"id": "w-traffic", "widget_type": "traffic", "x": 42.15, "y": 32.95, "w": 57.85, "h": 67.05, "z": 1, "props": {}},
            {"id": "w-weather", "widget_type": "weather", "x": 0.63, "y": 0.83, "w": 41.52, "h": 99.17, "z": 1, "props": {"units": "imperial"}}
        ]
    })).unwrap();
    db.save_layout(&layout).await.unwrap();
    let repository = ClientRepository::Postgres(db);
    assert_eq!(super::migrate_layout_representation(&repository).await.unwrap(), 1);
    let stored = repository.get_layout("rc-mixed").await.unwrap().unwrap();
    let by_id = |id: &str| stored.widgets.iter().find(|w| w.id == id).unwrap().clone();
    let title = by_id("w-title");
    assert!((title.x - 3.0).abs() < 1e-3 && (title.y - 3.0).abs() < 1e-3 && (title.w - 60.0).abs() < 1e-3 && (title.h - 14.0).abs() < 1e-3);
    assert_eq!(title.props, json!({"content": "Hello", "font_family": "Lobster"}));
    assert_eq!(by_id("w-clock").props, json!({"format": "hh:mm:ss A"}));
    let weather = by_id("w-weather");
    assert_eq!((weather.x, weather.y, weather.w), (0.63, 0.83, 41.52), "percent widgets are left alone");
    assert_eq!(by_id("w-traffic").w, 57.85);
    assert_eq!(super::migrate_layout_representation(&repository).await.unwrap(), 0, "idempotent");
}

#[tokio::test]
async fn rtsp_widget_password_is_sealed_and_never_returned() {
    use crate::addon_runtime::camera::CameraRegistry;
    let data = std::env::temp_dir().join(format!("rtsp-widget-{}-{}", std::process::id(), chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()));
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("SCREENTRA_CAMERA_RTSP_KEY_FILE", data.join("camera-rtsp.key"));
    let db = crate::test_db::store().await;
    let repository = ClientRepository::Postgres(db);
    let mut layout = camera_layout(vec![widget("cam", WidgetType::Camera, json!({
        "source_type": "rtsp",
        "rtsp_url": "rtsp://cam.lan:554/live",
        "rtsp_username": "admin",
        "rtsp_password": "TOPSECRET-rtsp",
        "rtsp_transport": "tcp",
        "rtsp_muted": true
    }))]);
    layout.id = "layout-rtsp-secret".into();
    let registry = CameraRegistry::open(&data);
    crate::camera_rtsp::prepare_layout_for_save_into(&repository, &mut layout, &registry).await.unwrap();
    repository.save_layout(&layout).await.unwrap();
    let stored = repository.get_layout("layout-rtsp-secret").await.unwrap().unwrap();
    let dumped = serde_json::to_string(&stored).unwrap();
    assert!(!dumped.contains("TOPSECRET-rtsp"), "{dumped}");
    assert!(stored.widgets[0].props.get("rtsp_password").is_none());
    assert_eq!(stored.widgets[0].props["rtsp_password_set"], json!(true));
    assert_eq!(stored.widgets[0].props["source_type"], json!("rtsp"));
    let camera_id = stored.widgets[0].props["addon_camera"].as_str().unwrap().to_string();
    assert_eq!(registry.credential(&camera_id).as_deref(), Some("admin:TOPSECRET-rtsp"));

    let mut public = stored.clone();
    crate::camera_rtsp::redact_public(&mut public);
    let public_json = serde_json::to_string(&public).unwrap();
    assert!(!public_json.contains("TOPSECRET-rtsp"));
    assert!(!public_json.contains("cam.lan"));
    assert!(public.widgets[0].props.get("rtsp_url").is_none());

    let mut editor = stored.clone();
    crate::camera_rtsp::annotate_editor_secrets(&repository, &mut editor).await.unwrap();
    assert_eq!(editor.widgets[0].props["rtsp_url"], json!("rtsp://cam.lan:554/live"));
    assert!(editor.widgets[0].props.get("rtsp_password").is_none());
    assert_eq!(editor.widgets[0].props["rtsp_password_set"], json!(true));
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn image_channel_answers_are_served_as_raw_images_only() {
    use crate::addon_runtime::gateway::ChannelResponse;
    use crate::addon_runtime::http::image_response;
    use crate::addon_runtime::RuntimeError;
    let ok = |payload: Value| Ok(ChannelResponse { payload, stale: false, at: "x".into() });
    let r = image_response(ok(json!({"content_type": "image/PNG", "base64": "iVBORw=="})));
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "image/png");
    assert_eq!(r.headers()["cache-control"], "no-store, max-age=0");
    for bad in [
        json!({"content_type": "text/html", "base64": "PGh0bWw+"}),
        json!({"content_type": "image/svg+xml", "base64": "PHN2Zz4="}),
        json!({"content_type": "image/png", "base64": "not base64!"}),
        json!({"content_type": "image/png", "base64": ""}),
        json!({"content_type": "image/png", "base64": "A".repeat(6 * 1024 * 1024)}),
        json!({"events": []}),
    ] {
        assert_eq!(image_response(ok(bad.clone())).status(), 502, "{}", &bad.to_string()[..40.min(bad.to_string().len())]);
    }
    let soft = |code: &str| Err(RuntimeError::new(502, "provider_unavailable", format!("the provider has no data ({code})")));
    assert_eq!(image_response(soft("not_configured")).status(), 503);
    assert_eq!(image_response(soft("upstream_unavailable")).status(), 502);
    assert_eq!(image_response(Err(RuntimeError::new(404, "not_found", "x"))).status(), 404);
}
