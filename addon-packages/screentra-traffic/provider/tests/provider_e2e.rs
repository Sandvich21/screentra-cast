//! The provider against a scripted host: channel routing, batching, secrets, gzip and the core's response
//! shapes, including the core's `traffic_events_no_network` golden.

use base64::Engine as _;
use screentra_traffic_provider::{provide, Host};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;

#[derive(Default)]
struct Mock {
    /// channel -> raw upstream body (absent = upstream_status error)
    bodies: BTreeMap<String, Vec<u8>>,
    secrets_missing: Vec<&'static str>,
    calls: Vec<Value>,
    published: Vec<(String, Value)>,
}

impl Mock {
    fn body(&mut self, channel: &str, v: &Value) {
        self.bodies.insert(channel.into(), serde_json::to_vec(v).unwrap());
    }
    fn answer(&self, req: &Value) -> Value {
        let channel = req["channel"].as_str().unwrap();
        if self.secrets_missing.contains(&channel) {
            return json!({"ok": false, "error": "secret_missing"});
        }
        let key = match req["params"].as_object() {
            Some(p) if !p.is_empty() => format!("{channel}:{}", p.values().map(|v| v.as_str().unwrap()).collect::<Vec<_>>().join(":")),
            _ => channel.to_string(),
        };
        match self.bodies.get(&key).or_else(|| self.bodies.get(channel)) {
            Some(b) => json!({"ok": true, "status": 200, "stale": false, "at": "x",
                "payload": {"content_type": "application/json", "base64": base64::engine::general_purpose::STANDARD.encode(b)}}),
            None => json!({"ok": false, "error": "upstream_status"}),
        }
    }
}

impl Host for Mock {
    fn now(&mut self) -> i64 {
        1_790_000_000
    }
    fn fetch_json(&mut self, request: &Value) -> Option<Value> {
        self.calls.push(request.clone());
        if let Some(batch) = request.get("batch").and_then(Value::as_array) {
            assert!(batch.len() <= 64);
            return Some(json!({"ok": true, "results": batch.iter().map(|r| self.answer(r)).collect::<Vec<_>>()}));
        }
        Some(self.answer(request))
    }
    fn publish(&mut self, channel: &str, value: Value) {
        self.published.push((channel.into(), value));
    }
    fn log(&mut self, _level: i32, _message: &str) {}
}

fn ask(host: &mut Mock, channel: &str, params: Value) -> Value {
    provide(host, &json!({"channel": channel, "params": params}))
}

fn mask(mut v: Value) -> Value {
    if v.get("fetched_at").is_some() {
        v["fetched_at"] = json!("<masked>");
    }
    v
}

#[test]
fn reproduces_the_cores_no_network_golden() {
    let mut host = Mock { secrets_missing: vec!["ny511"], ..Default::default() };
    let unsupported = mask(ask(&mut host, "events", json!({"lat": "0", "lon": "0", "radius_miles": "500"})));
    let new_york = mask(ask(&mut host, "events", json!({"lat": "40.7128", "lon": "-74.0060"})));
    let missing = screentra_traffic_provider::parse_events_query(&json!({"lon": "1"})).unwrap_err();
    let range = screentra_traffic_provider::parse_events_query(&json!({"lat": "100", "lon": "1"})).unwrap_err();
    let actual = json!({
        "unsupported_region_radius_clamped": unsupported,
        "new_york_without_key": new_york,
        "missing_lat": [missing.0, missing.1],
        "out_of_range": [range.0, range.1],
    });
    let mut rendered = serde_json::to_string_pretty(&actual).unwrap();
    rendered.push('\n');
    let golden = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tests/golden/traffic_events_no_network.json")).unwrap();
    assert_eq!(golden, rendered);
    assert!(host.published.is_empty(), "nothing is published without data");
}

#[test]
fn penndot_without_a_login_falls_back_to_the_public_511pa_map_with_batched_tooltips() {
    let mut host = Mock { secrets_missing: vec!["penndot_rcrs"], ..Default::default() };
    // Two events near Harrisburg on one layer, one far away; every other layer fails upstream.
    host.body("pa511_icons:ActiveRoadwork", &json!({"item2": [
        {"itemId": "a1", "location": [40.2732, -76.8867]},
        {"itemId": "a2", "location": [40.30, -76.90]},
        {"itemId": "far", "location": [41.9, -80.0]}
    ]}));
    // (params in key order: id, layer)
    host.bodies.insert("pa511_tooltip:a1:ActiveRoadwork".into(), b"<h4>Roadwork</h4><div class=\"descSection\">Lane <b>closed</b></div><table><tr><td><strong>Location</strong> I-81 </td></tr><tr><td><strong>Last Updated</strong> today</td></tr></table>".to_vec());
    host.bodies.insert("pa511_tooltip:a2:ActiveRoadwork".into(), b"<h4>Crash ahead</h4><div class=\"descSection\">Crash on ramp</div>".to_vec());
    let out = ask(&mut host, "events", json!({"lat": "40.2732", "lon": "-76.8867"}));
    assert_eq!(out["source"], "511pa_public_map");
    assert_eq!(out["message"], "Public 511PA map feed; coverage may be incomplete or delayed");
    assert!(out.get("available").is_none());
    let events = out["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    let a1 = events.iter().find(|e| e["id"] == "a1").unwrap();
    assert_eq!(a1["event_type"], "Roadwork");
    assert_eq!(a1["description"], "Lane closed");
    assert_eq!(a1["road"], "I-81");
    assert_eq!(a1["category"], "roadwork");
    let a2 = events.iter().find(|e| e["id"] == "a2").unwrap();
    assert_eq!(a2["category"], "crash");
    // 1 penndot try + one batch of 9 layers + one batch of 2 tooltips.
    assert_eq!(host.calls.len(), 3, "{:?}", host.calls);
    assert_eq!(host.calls[1]["batch"].as_array().unwrap().len(), 9);
    assert_eq!(host.calls[2]["batch"].as_array().unwrap().len(), 2);
    assert_eq!(host.published.len(), 1);
    assert_eq!(host.published[0].0, "events_latest");
    assert_eq!(host.published[0].1["count"], 2);
}

#[test]
fn penndot_with_a_login_uses_rcrs_and_a_failure_is_a_soft_error() {
    let mut host = Mock::default();
    host.body("penndot_rcrs", &json!({"Values": [{"EventID": 7, "IncidentLocLatLong": "40.2732,-76.8867", "EventType": "Closure", "Facility": "PA-581"}]}));
    let out = ask(&mut host, "events", json!({"lat": "40.2732", "lon": "-76.8867", "radius_miles": "5"}));
    assert_eq!(out["source"], "penndot_rcrs");
    assert!(out.get("message").is_none() && out.get("available").is_none());
    assert_eq!(out["events"][0]["road"], "PA-581");
    assert_eq!(out["radius_miles"], json!(5.0));
    let mut down = Mock::default();
    assert_eq!(ask(&mut down, "events", json!({"lat": "40.2732", "lon": "-76.8867"})), json!({"$error": "upstream_unavailable"}));
    assert_eq!(down.calls.len(), 1, "a configured login that fails does not fall back");
}

#[test]
fn saskatchewan_posts_the_fixed_list_query_and_reads_gzip_map_icons() {
    let mut host = Mock::default();
    host.body("sk511_list", &json!({"data": [{"id": "1", "layerName": "Incidents", "type": "Collision", "roadwayName": "Hwy 1", "description": "Crash"}]}));
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&serde_json::to_vec(&json!({"item2": [{"itemId": "1", "location": [50.4452, -104.6189]}]})).unwrap()).unwrap();
    host.bodies.insert("sk511_icons:Incidents".into(), gz.finish().unwrap());
    host.body("sk511_icons", &json!({"item2": []}));
    let out = ask(&mut host, "events", json!({"lat": "50.4452", "lon": "-104.6189"}));
    assert_eq!(out["source"], "saskatchewan_511");
    assert_eq!(out["available"], true);
    let list_call = host.calls.iter().find(|c| c["channel"] == "sk511_list").expect("the list is one POST channel");
    assert_eq!(list_call["params"], json!({}));
}

#[test]
fn unknown_channels_and_bad_parameters_are_soft_errors() {
    let mut host = Mock::default();
    assert_eq!(ask(&mut host, "nope", json!({})), json!({"$error": "unknown_channel"}));
    assert_eq!(ask(&mut host, "events", json!({"lat": "x", "lon": "1"})), json!({"$error": "bad_params"}));
    assert_eq!(ask(&mut host, "map", json!({"lat": "91", "lon": "1"})), json!({"$error": "bad_params"}));
    assert!(host.calls.is_empty());
}

#[test]
fn map_snippet_builds_the_cores_marker_and_needs_its_key() {
    let mut host = Mock { secrets_missing: vec!["google_static_map"], ..Default::default() };
    assert_eq!(ask(&mut host, "map", json!({"lat": "40", "lon": "-75", "category": "CRASH"})), json!({"$error": "not_configured"}));
    assert_eq!(host.calls[0]["params"], json!({"center": "40.000000,-75.000000", "markers": "color:red|label:C|40.000000,-75.000000"}));
    let mut host = Mock::default();
    host.bodies.insert("google_static_map".into(), vec![0x89, b'P', b'N', b'G']);
    // The mock labels every body application/json: not an image.
    assert_eq!(ask(&mut host, "map", json!({"lat": "40", "lon": "-75"})), json!({"$error": "not_an_image"}));
}

#[test]
fn upstream_numbers_parse_like_the_core_did() {
    // Live Nebraska parity (Phase 4): the core parsed upstream text with serde_json's default parser, which is not
    // always correctly rounded.  The provider must do the same, or coordinates move by 1 ULP vs the old server.
    let v: Value = serde_json::from_str("-96.71214699999999").unwrap();
    assert_eq!(v.as_f64().unwrap().to_string(), "-96.712147", "default (core) parse, not float_roundtrip");
}
