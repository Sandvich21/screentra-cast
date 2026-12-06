//! Characterization (golden) tests for the built-in traffic feature.
//!
//! No network: only pure provider selection and `normalize_*` transforms are
//! exercised with canned upstream payloads.  Output is pinned under
//! `tests/golden/traffic_*.json`.

use super::*;
use crate::golden::assert_golden;
use serde_json::json;

fn query(lat: f64, lon: f64, radius_miles: f64) -> TrafficQuery {
    TrafficQuery {
        lat,
        lon,
        radius_miles,
    }
}

#[test]
fn golden_provider_selection_table() {
    let points: &[(&str, f64, f64)] = &[
        ("harrisburg_pa", 40.2732, -76.8867),
        ("philadelphia_pa", 39.9526, -75.1652),
        ("baltimore_md", 39.2904, -76.6122),
        ("nyc_ny", 40.7128, -74.0060),
        ("albany_ny", 42.6526, -73.7562),
        ("winnipeg_mb", 49.8951, -97.1384),
        ("regina_sk", 50.4452, -104.6189),
        ("fredericton_nb", 45.9636, -66.6431),
        ("halifax_ns", 44.6488, -63.5752),
        ("st_johns_nl", 47.5615, -52.7126),
        ("charlottetown_pe", 46.2382, -63.1311),
        ("whitehorse_yt", 60.7212, -135.0568),
        ("yellowknife_nt", 62.4540, -114.3718),
        ("nashville_tn", 36.1627, -86.7816),
        ("billings_mt", 45.7833, -108.5007),
        ("rapid_city_sd", 44.0805, -103.2310),
        ("birmingham_al", 33.5186, -86.8104),
        ("little_rock_ar", 34.7465, -92.2896),
        ("lincoln_ne", 40.8131, -96.5688),
        ("charleston_wv", 38.3498, -81.6326),
        ("columbia_sc", 34.0007, -81.0348),
        ("hartford_ct", 41.7658, -72.6734),
        ("newark_nj", 40.7357, -74.1724),
        ("calgary_ab", 51.0447, -114.0719),
        ("salt_lake_ut", 40.7608, -111.8910),
        ("des_moines_ia", 41.5868, -93.6250),
        ("madison_wi", 43.0731, -89.4012),
        ("minneapolis_mn", 44.9778, -93.2650),
        ("louisville_ky", 38.2527, -85.7585),
        ("boise_id", 43.6150, -116.2023),
        ("indianapolis_in", 39.7684, -86.1581),
        ("raleigh_nc", 35.7796, -78.6382),
        ("seattle_wa", 47.6062, -122.3321),
        ("jackson_ms", 32.2988, -90.1848),
        ("fargo_nd", 46.8772, -96.7898),
        ("phoenix_az", 33.4484, -112.0740),
        ("st_louis_mo", 38.6270, -90.1994),
        ("wichita_ks", 37.6872, -97.3301),
        ("baton_rouge_la", 30.4515, -91.1871),
        ("honolulu_hi", 21.3069, -157.8583),
        ("portland_me", 43.6591, -70.2568),
        ("montreal_qc", 45.5017, -73.5673),
        ("toronto_on", 43.6532, -79.3832),
        ("austin_tx", 30.2672, -97.7431),
        ("anchorage_ak", 61.2181, -149.9003),
        ("miami_fl", 25.7617, -80.1918),
        ("atlanta_ga", 33.7490, -84.3880),
        ("vancouver_bc", 49.2827, -123.1207),
        ("chicago_il", 41.8781, -87.6298),
        ("london_uk", 51.5074, -0.1278),
        ("null_island", 0.0, 0.0),
    ];
    let mut rows = Vec::new();
    for (name, lat, lon) in points {
        let provider = TrafficProvider::select(&query(*lat, *lon, 25.0), None, None);
        rows.push(json!({
            "name": name,
            "source": provider.source(),
            "available": provider.is_available(),
            "delayed_or_incomplete": provider.delayed_or_incomplete(),
            "is_ibi511": provider.is_ibi511(),
        }));
    }
    let with_credentials =
        TrafficProvider::select(&query(40.2732, -76.8867, 25.0), Some("user"), Some("pw"));
    let empty_password =
        TrafficProvider::select(&query(40.2732, -76.8867, 25.0), Some("user"), Some(""));
    assert_golden(
        "traffic_provider_selection",
        &json!({
            "rows": rows,
            "pa_with_credentials": with_credentials.source(),
            "pa_with_empty_password": empty_password.source(),
        }),
    );
}

#[test]
fn golden_normalizers_with_canned_upstream_payloads() {
    let penndot = json!({"Values": [
        {"EventID": 2, "IncidentLocLatLong":"40.0,-75.0", "EventType":"Closure", "Facility":"Near Road",
         "Direction":"North", "Description":"Closed for bridge repair", "LaneStatus":"closed",
         "CountyName":"A", "LastUpdate":"2026-10-09T12:00:00", "DetourInEffect":"Yes"},
        {"EventID": 3, "IncidentLocLatLong":"40.004,-75.004", "EventType":"Accident", "Facility":"I-76",
         "Description":"Crash on shoulder", "LaneStatus":"open", "CountyName":"B"},
        {"EventID": 1, "IncidentLocLatLong":"41.0,-75.0", "EventType":"Delay", "Facility":"Far Road"}
    ]});
    let maryland = json!([
        {"id":"md-1","lat":39.30,"lon":-76.60,"incidentType":"Closure","description":"Crash blocking lanes",
         "lanesStatus":"closed","name":"I-95 at Exit 50","direction":"North","county":"Baltimore City",
         "lastCachedDataUpdateTime":1791572735435_i64},
        {"id":"md-far","lat":40.70,"lon":-74.00,"incidentType":"Other"}
    ]);
    let new_york = json!({"data": [
        {"id":"ny-1","lat":"40.7130","lng":"-74.0062","eventType":"Accident","description":"Crash blocking one lane",
         "lanesStatus":"One lane closed","roadway":"I-87","direction":"North","county":"New York",
         "lastUpdated":"2026-10-09T15:00:00Z"},
        {"id":"ny-far","lat":42.0,"lng":-73.0,"eventType":"Closure"}
    ]});
    let wzdx = json!({"features": [
        {"id":"wz-1","geometry":{"type":"LineString","coordinates":[[-74.1702,40.7352],[-74.16,40.74]]},
         "properties":{"core_details":{"event_type":"work-zone","road_names":["I-280"],"direction":"eastbound",
         "description":"Roadwork with lane restrictions","update_date":"2026-10-09T15:00:00Z"},
         "vehicle_impact":"some-lanes-closed"}},
        {"id":"wz-far","geometry":{"type":"Point","coordinates":[-73.0,42.0]},"properties":{"core_details":{"event_type":"work-zone"}}}
    ]});
    let tennessee = vec![
        json!({"geometry":{"x":-86.7816,"y":36.1627},"attributes":{"UUID":"tn-1","PUBLISH_DATETIME":1791550285000i64,
            "TYPE":"ACCIDENT","SUBTYPE":"ACCIDENT_MINOR","REPORT_DESC":"Crash on I-40","STREET":"I-40 E","CITY":"Nashville, TN"}}),
        json!({"geometry":{"x":-87.0,"y":37.0},"attributes":{"UUID":"tn-far","TYPE":"JAM"}}),
    ];
    let iteris = vec![
        json!({"id":"mt-1","geometry":{"type":"Point","coordinates":["-108.5007","45.7833"]},
            "properties":{"event_id":"mt-1","category":"cnstr","headline":"Road Work",
            "report":"Lane <b>closed</b> for construction.","route":"US-87","dir":"B","last_update":1791573657i64}}),
        json!({"geometry":{"type":"Point","coordinates":["-110.0","47.0"]},"properties":{"event_id":"far","report":"Far"}}),
    ];
    assert_golden(
        "traffic_normalizers",
        &json!({
            "penndot": normalize_penndot_events(&penndot, &query(40.0, -75.0, 1.0)),
            "penndot_wide": normalize_penndot_events(&penndot, &query(40.0, -75.0, 200.0)),
            "maryland": normalize_maryland_events(&maryland, &query(39.29, -76.61, 10.0)),
            "new_york": normalize_new_york_events(&new_york, &query(40.7128, -74.0060, 10.0)),
            "wzdx": normalize_wzdx_events(&wzdx, &query(40.735, -74.170, 10.0)),
            "tennessee_waze": normalize_tennessee_waze_events(&tennessee, &query(36.1627, -86.7816, 1.0)),
            "iteris": normalize_iteris_events(&iteris, &query(45.7833, -108.5007, 1.0)),
            "empty_penndot": normalize_penndot_events(&json!({}), &query(40.0, -75.0, 25.0)),
        }),
    );
}

#[test]
fn golden_category_and_distance_helpers() {
    let events = [
        json!({"EventType":"Accident"}),
        json!({"EventType":"Closure"}),
        json!({"EventType":"Construction"}),
        json!({"EventType":"Delay"}),
        json!({"EventType":"Weather"}),
        json!({"EventType":"Something else"}),
        json!({}),
    ];
    let categories: Vec<_> = events.iter().map(traffic_event_category).collect();
    let distance = (traffic_distance_miles(40.0, -75.0, 40.0, -74.0) * 100.0).round() / 100.0;
    assert_golden(
        "traffic_helpers",
        &json!({"categories": categories, "one_degree_lon_at_40n_miles": distance}),
    );
}
