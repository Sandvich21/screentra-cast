//! Phase 4: the bundled first-party traffic add-on (`addon-packages/screentra-traffic`) end to end:
//! public gateway path -> sandboxed helper -> the add-on's WASM provider (the
//! core's `traffic.rs`, moved) -> its declared egress channels (mock DNS + transport).  The no-network answers
//! must reproduce the core's pre-Phase-4 golden `tests/golden/traffic_events_no_network.json` exactly.
//!
//! `e2e_` tests need the real helper binary (`SCREENTRA_CAST_ADDON_HOST_BIN`) and skip loudly otherwise.

use super::super::assets::TrustSource;
use super::*;
use crate::addon_pkg::PkgResult;
use crate::addon_runtime::provider::{ProviderConfig, ProviderHost};
use crate::golden::mask;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const TRAFFIC: &str = "screentra.traffic";
const PENNDOT: &str = "eventsdata.dot.pa.gov";
const GMAPS: &str = "maps.googleapis.com";
const MD: &str = "chart.maryland.gov";

fn helper_bin() -> Option<PathBuf> {
    std::env::var(super::super::provider::ENV_HOST_BIN).ok().map(PathBuf::from).filter(|p| p.is_file())
}

macro_rules! need_helper {
    () => {
        match helper_bin() {
            Some(p) => p,
            None => {
                eprintln!("SKIP (not run): set SCREENTRA_CAST_ADDON_HOST_BIN to the screentra-addon-host binary");
                return;
            }
        }
    };
}

fn package_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("addon-packages/screentra-traffic/package")
}

fn traffic_manifest() -> PackageManifest {
    serde_json::from_slice(&std::fs::read(package_dir().join("manifest.json")).unwrap()).unwrap()
}

fn traffic_files() -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                if rel != "manifest.json" {
                    out.insert(rel, std::fs::read(&path).unwrap());
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(&package_dir(), &package_dir(), &mut out);
    out
}

struct Fixed(Arc<TrustStore>);
impl TrustSource for Fixed {
    fn trust(&self, _now: DateTime<Utc>) -> PkgResult<Arc<TrustStore>> {
        Ok(self.0.clone())
    }
}

struct TX {
    store: TestStore,
    transport: Arc<MockTransport>,
    gateway: Gateway,
    events: Vec<crate::addon_pkg::AuditEvent>,
}

/// Seed the traffic package signed by a first-party key, with the given secret slots set.
fn tx(helper: Option<PathBuf>, secrets: &[(&str, &str)]) -> TX {
    let key = key();
    let trust = Arc::new(store_with(vec![trust_key(&key, Tier::FirstParty, &["screentra"])]));
    let store = TestStore::new("traffic");
    let bytes = build_signed_package(traffic_manifest(), &traffic_files(), &key, signed_at()).unwrap();
    let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: "seed", seed: true };
    let outcome = store.install(&raw(&bytes), &trust, &opts).map_err(|f| f.error).unwrap();
    let mut events = outcome.events;
    let resolver = Arc::new(MockResolver::default());
    for (i, host) in [PENNDOT, GMAPS, MD].iter().enumerate() {
        resolver.script(host, vec![vec![["93.184.216.40", "93.184.216.41", "93.184.216.42"][i]]]);
    }
    let transport = Arc::new(MockTransport::default());
    let loader = Arc::new(AddonLoader::new(PackageStore::new(store.root().to_path_buf()), Arc::new(Fixed(trust))));
    let mem = MemorySecrets::default();
    for (slot, value) in secrets {
        mem.set(TRAFFIC, slot, value);
    }
    let mut gateway = Gateway::new(loader, Fetcher::new(resolver, transport.clone()), Arc::new(mem), GatewayConfig::default());
    if let Some(bin) = helper {
        let mut c = ProviderConfig::new(bin);
        c.compute_timeout = Duration::from_secs(30);
        gateway = gateway.with_provider_host(Arc::new(ProviderHost::new(c)));
    }
    events.retain(|e| e.event_type.starts_with("addon."));
    TX { store, transport, gateway, events }
}

fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

impl TX {
    /// What `/api/addons/screentra.traffic/public/events` answers (the payload).
    async fn events(&self, pairs: &[(&str, &str)], at: Instant) -> Result<Value, crate::addon_runtime::RuntimeError> {
        self.gateway.request_public(TRAFFIC, "events", &params(pairs), now(), at).await.map(|r| r.payload)
    }
}

/// A part of the Phase 4 golden (recorded through the removed compatibility route), kept as the parity reference.
fn phase4_golden(key: &str) -> Value {
    let all: Value = serde_json::from_str(include_str!("../../tests/golden/traffic_events_no_network.json")).unwrap();
    all[key].clone()
}

// ---- no helper needed -------------------------------------------------------

#[test]
fn the_bundled_manifest_parses_and_declares_the_cores_feeds_only() {
    let m = traffic_manifest();
    assert_eq!(m.id, TRAFFIC);
    assert_eq!(m.version, env!("CARGO_PKG_VERSION"), "the bundled add-on is pinned to the core release");
    let channels = crate::addon_pkg::channels::parse_channels(&m.capabilities).unwrap();
    let mut egress = 0;
    for c in &channels {
        if let crate::addon_pkg::channels::ChannelDecl::Http(h) = c {
            egress += 1;
            assert!(h.url_template.starts_with("https://"), "{}", h.url_template);
        }
    }
    assert_eq!(egress, 58);
    let egress_bytes = serde_json::to_string(&m.capabilities.iter().find(|c| c.kind == "network_egress").unwrap().params).unwrap().len();
    assert!(egress_bytes > crate::addon_pkg::manifest::MAX_CAPABILITY_PARAMS_BYTES && egress_bytes <= crate::addon_pkg::manifest::MAX_EGRESS_PARAMS_BYTES, "{egress_bytes}");
    assert_eq!(crate::addon_pkg::manifest::max_capability_params_bytes("widget_provide"), 8 * 1024);
    let public: Vec<&str> = channels
        .iter()
        .filter_map(|c| match c {
            crate::addon_pkg::channels::ChannelDecl::Provider(p) if p.public => Some(p.name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(public, vec!["events", "map"]);
    let wasm = traffic_files().remove("wasm/traffic.wasm").expect("prebuilt provider is checked in");
    let sum = crate::addon_pkg::sha256_hex(&wasm);
    let recorded = std::fs::read_to_string(package_dir().join("../wasm.sha256")).unwrap();
    assert!(recorded.starts_with(&sum), "addon-packages/screentra-traffic/wasm.sha256 must match the checked-in wasm");
    // The channel table the provider routes by is the one the manifest declares.
    let table: Value = serde_json::from_slice(&std::fs::read(package_dir().join("../provider/src/channels.json")).unwrap()).unwrap();
    assert_eq!(table.as_array().unwrap().len(), 58);
}

#[test]
fn seeding_pre_approves_the_providers() {
    let t = tx(None, &[]);
    let state = t.store.state(TRAFFIC).unwrap().unwrap();
    assert!(state.enabled);
    let grant = state.current_record().unwrap().grant.clone().unwrap();
    assert_eq!(grant.source, "seed");
    assert_eq!(grant.approvals, vec!["providers".to_string()]);
    assert!(t.events.iter().any(|e| e.event_type == "addon.approval.grant"));
}

#[tokio::test]
async fn only_the_public_channels_are_public() {
    let t = tx(None, &[]);
    let addon = t.gateway.loader().load_active(TRAFFIC, now()).unwrap();
    let d = addon.public_descriptor().expect("first-party add-on with public channels");
    let names: Vec<&str> = d["channels"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["events", "map"]);
    assert_eq!(d["player_cache"], "cacheable");
    assert!(d["channels"].as_array().unwrap().iter().all(|c| c["player_cache"] == "cacheable"));
    assert!(!d.to_string().contains(PENNDOT));
    for hidden in ["events_latest", "penndot_rcrs", "google_static_map"] {
        let r = t.gateway.request_public(TRAFFIC, hidden, &BTreeMap::new(), now(), Instant::now()).await;
        assert_eq!(r.unwrap_err().code, "unknown_channel", "{hidden}");
    }
}

// ---- end to end (real helper + the add-on's wasm) ---------------------------

#[tokio::test]
async fn e2e_reproduces_the_core_no_network_golden() {
    let bin = need_helper!();
    let t = tx(Some(bin), &[]);
    let t0 = Instant::now();
    // (the removed route clamped radius_miles to 1-100; the channel takes the clamped value)
    let mut unsupported = t.events(&[("lat", "0"), ("lon", "0"), ("radius_miles", "100")], t0).await.expect("unsupported region");
    mask(&mut unsupported, "/fetched_at");
    let mut new_york = t.events(&[("lat", "40.7128"), ("lon", "-74.006"), ("radius_miles", "25")], t0).await.expect("new york without a key");
    mask(&mut new_york, "/fetched_at");
    assert_eq!(t.transport.calls(), 0, "no upstream request for either answer");
    assert_eq!(unsupported, phase4_golden("unsupported_region_radius_clamped"));
    assert_eq!(new_york, phase4_golden("new_york_without_key"));
}

#[tokio::test]
async fn e2e_penndot_login_cache_publish_and_failure() {
    let bin = need_helper!();
    let t = tx(Some(bin), &[("penndot_rcrs", "u:p")]);
    let t0 = Instant::now();
    t.transport.ok_json(r#"{"Values":[{"EventID":7,"IncidentLocLatLong":"40.2732,-76.8867","EventType":"Closure","Facility":"PA-581"}]}"#);
    let started = Instant::now();
    let fresh = t.events(&[("lat", "40.2732"), ("lon", "-76.8867"), ("radius_miles", "5")], t0).await.expect("penndot");
    eprintln!("penndot provider round trip: {:?}", started.elapsed());
    assert_eq!(fresh["source"], "penndot_rcrs");
    assert_eq!(fresh["configured"], true);
    assert_eq!(fresh["events"][0]["road"], "PA-581");
    assert_eq!(fresh["center"], json!({"lat": 40.2732, "lon": -76.8867}));
    assert_eq!(fresh["radius_miles"], json!(5.0));
    let seen = t.transport.last();
    assert_eq!(seen.url, "https://eventsdata.dot.pa.gov/liveEvents");
    let basic = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("u:p"));
    assert!(seen.headers.iter().any(|(k, v)| k == "Authorization" && *v == basic), "the login travels as HTTP basic");
    // Cached for 30 s at the events channel.
    let cached = t.events(&[("lat", "40.2732"), ("lon", "-76.8867"), ("radius_miles", "5")], t0 + Duration::from_secs(10)).await.unwrap();
    assert_eq!(cached, fresh);
    assert_eq!(t.transport.calls(), 1);
    // Published for the calendar.
    let sha = t.gateway.loader().load_active(TRAFFIC, now()).unwrap().record.manifest_sha256.clone();
    let (latest, _) = t.gateway.bus().read(TRAFFIC, &sha, "events_latest").expect("published");
    assert_eq!(latest["count"], 1);
    assert_eq!(latest["source"], "penndot_rcrs");
    // Another place, upstream down, nothing cached: the old 502 message (a login that fails does not fall back).
    let e = t.events(&[("lat", "40.5"), ("lon", "-76.5"), ("radius_miles", "25")], t0 + Duration::from_secs(11)).await.unwrap_err();
    assert_eq!((e.status, e.code), (502, "provider_unavailable"));
}

#[tokio::test]
async fn e2e_maryland_chart_public_feed() {
    let bin = need_helper!();
    let t = tx(Some(bin), &[]);
    t.transport.ok_json(r#"{"data":[]}"#);
    let r = t.events(&[("lat", "39.29"), ("lon", "-76.61"), ("radius_miles", "25")], Instant::now()).await;
    let urls: Vec<String> = t.transport.seen.lock().unwrap().iter().map(|s| s.url.clone()).collect();
    assert_eq!(urls, vec!["https://chart.maryland.gov/DataFeeds/GetIncidentJson"]);
    let v = r.expect("maryland");
    assert_eq!(v["source"], "maryland_chart");
    assert_eq!(v["message"], "Maryland CHART public feed; coverage may be incomplete or delayed");
    assert_eq!(v["events"], json!([]));
}

#[tokio::test]
async fn e2e_map_snippet_url_and_image() {
    let bin = need_helper!();
    let t = tx(Some(bin), &[("google_maps_static_api_key", "k")]);
    t.transport.push(Ok(RawResponse { status: 200, location: None, content_type: Some("image/png".into()), body: vec![0x89, b'P', b'N', b'G', 1, 2, 3] }));
    // Served raw by `/api/addons/screentra.traffic/public/map/image` (Phase 6; was `/api/traffic/map.png`).
    let r = t.gateway.request_public(TRAFFIC, "map", &params(&[("lat", "40"), ("lon", "-75"), ("category", "closure")]), now(), Instant::now()).await;
    let resp = crate::addon_runtime::http::image_response(r);
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-type"], "image/png");
    assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    assert_eq!(body.to_vec(), vec![0x89, b'P', b'N', b'G', 1, 2, 3]);
    let url = t.transport.last().url;
    let expected = "https://maps.googleapis.com/maps/api/staticmap?center=40.000000%2C-75.000000&zoom=14&size=640x360&scale=2&maptype=roadmap&markers=color%3Aorange%7Clabel%3AR%7C40.000000%2C-75.000000&key=k";
    assert!(url == expected, "map URL differs from the core's: {}", url.replace("key=k", "key=<k>"));
    // Not an image: 502, never the upstream body.
    t.transport.push(Ok(RawResponse { status: 200, location: None, content_type: Some("text/html".into()), body: b"<html>".to_vec() }));
    let r = t.gateway.request_public(TRAFFIC, "map", &params(&[("lat", "41"), ("lon", "-75")]), now(), Instant::now()).await;
    assert_eq!(crate::addon_runtime::http::image_response(r).status(), 502);
}

/// Phase 4 live parity: a provider answer is serialized (shortest round-trip) by the add-on and parsed again by the
/// helper and the gateway.  Those re-parses must be exact (`float_roundtrip`), or a value the core produced moves by
/// 1 ULP (e.g. `-96.71214699999999` -> `-96.712147`).  (Moved from the removed `traffic_compat.rs`.)
#[test]
fn provider_output_numbers_reparse_exactly() {
    for text in ["-96.71214699999999", "40.827076999999996", "40.827077"] {
        let v: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(v.to_string(), text);
    }
}
