//! Phase 3: the bundled first-party weather add-on (`addon-packages/screentra-weather`) end to end:
//! public gateway path -> sandboxed helper -> the add-on's WASM provider -> its declared NWS channels (mock DNS +
//! transport).  The forecast must reproduce the core's pre-Phase-3 golden `tests/golden/weather_forecast_nws.json`
//! (fresh, cached, stale).  Its validation/502 rows were the removed compatibility route's (Phase 6).
//!
//! `e2e_` tests need the real helper binary (`SCREENTRA_CAST_ADDON_HOST_BIN`) and skip loudly otherwise.

use super::super::assets::TrustSource;
use super::*;
use crate::addon_pkg::PkgResult;
use crate::addon_runtime::provider::{ProviderConfig, ProviderHost};
use crate::golden::mask;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const WEATHER: &str = "screentra.weather";
const NWS: &str = "api.weather.gov";
const OSM: &str = "nominatim.openstreetmap.org";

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
    Path::new(env!("CARGO_MANIFEST_DIR")).join("addon-packages/screentra-weather/package")
}

fn weather_manifest() -> PackageManifest {
    serde_json::from_slice(&std::fs::read(package_dir().join("manifest.json")).unwrap()).unwrap()
}

/// Every file of the package source except the manifest, as `pack` would collect them.
fn weather_files() -> BTreeMap<String, Vec<u8>> {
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

struct WX {
    store: TestStore,
    transport: Arc<MockTransport>,
    gateway: Gateway,
    events: Vec<crate::addon_pkg::AuditEvent>,
    /// `screentra.weather`, or `acme.weather` for other tiers (the `screentra.*` namespace is reserved for
    /// first-party keys, so the same package under a third-party key has to use another id).
    id: String,
}

/// Seed the weather package signed by a key of `tier` (seeding itself only accepts first-party keys, so
/// other tiers are installed as an admin upload under `acme.weather` and approved by hand).
fn wx(tier: Tier, helper: Option<PathBuf>) -> WX {
    let key = key();
    let trust = Arc::new(store_with(vec![trust_key(&key, tier, &["screentra", "acme"])]));
    let store = TestStore::new("weather");
    let seeded = tier == Tier::FirstParty;
    let mut manifest = weather_manifest();
    if !seeded {
        manifest.id = "acme.weather".into();
    }
    let id = manifest.id.clone();
    let bytes = build_signed_package(manifest, &weather_files(), &key, signed_at()).unwrap();
    let opts = InstallOptions {
        server_version: SERVER,
        now: now(),
        allowed_tiers: &Tier::ALL,
        allow_downgrade: false,
        source: if seeded { "seed" } else { "upload" },
        seed: seeded,
    };
    let outcome = store.install(&raw(&bytes), &trust, &opts).map_err(|f| f.error).unwrap();
    let mut events = outcome.events;
    if !seeded {
        store.set_enabled(&id, true, now()).map_err(|f| f.error).unwrap();
        store.set_approval(&id, "providers", true, "test-admin", now()).map_err(|f| f.error).unwrap();
    }
    let resolver = Arc::new(MockResolver::default());
    resolver.script(NWS, vec![vec!["93.184.216.34"]]);
    resolver.script(OSM, vec![vec!["93.184.216.35"]]);
    let transport = Arc::new(MockTransport::default());
    let loader = Arc::new(AddonLoader::new(PackageStore::new(store.root().to_path_buf()), Arc::new(Fixed(trust))));
    let mut gateway = Gateway::new(loader, Fetcher::new(resolver, transport.clone()), Arc::new(MemorySecrets::default()), GatewayConfig::default());
    if let Some(bin) = helper {
        let mut c = ProviderConfig::new(bin);
        c.compute_timeout = Duration::from_secs(10);
        gateway = gateway.with_provider_host(Arc::new(ProviderHost::new(c)));
    }
    events.retain(|e| e.event_type.starts_with("addon."));
    WX { store, transport, gateway, events, id }
}

fn geo(transport: &MockTransport, value: &Value) {
    transport.push(Ok(RawResponse {
        status: 200,
        location: None,
        content_type: Some("application/geo+json".into()),
        body: serde_json::to_vec(value).unwrap(),
    }));
}

fn period(start: &str, day: bool, temp: i64, wind: &str, short: &str, pop: Option<i64>) -> Value {
    json!({"startTime": start, "endTime": start, "isDaytime": day, "temperature": temp, "windSpeed": wind,
           "shortForecast": short, "probabilityOfPrecipitation": {"value": pop}})
}

/// The canned NWS payloads of the pre-Phase-3 characterization test (`write_nws_fixtures`).
fn serve_nws(transport: &MockTransport) {
    geo(transport, &json!({"properties": {
        "forecast": "https://api.weather.gov/gridpoints/TST/10,10/forecast",
        "forecastHourly": "https://api.weather.gov/gridpoints/TST/10,10/forecast/hourly",
        "timeZone": "America/Chicago"
    }}));
    geo(transport, &json!({"properties": {"periods": [
        period("2020-03-02T06:00:00-06:00", true, 61, "5 to 15 mph", "Patchy Fog then Partly Sunny", Some(20)),
        period("2020-03-02T18:00:00-06:00", false, 44, "10 mph", "Chance Showers And Thunderstorms", Some(40)),
        period("2020-03-03T06:00:00-06:00", true, 66, "15 mph", "Mostly Sunny", None),
        period("2020-03-03T18:00:00-06:00", false, 48, "5 mph", "Clear", Some(0)),
        period("2020-03-04T06:00:00-06:00", true, 58, "20 to 25 mph", "Rain And Snow Showers", Some(70))
    ]}}));
    geo(transport, &json!({"properties": {"periods": [
        period("2020-03-02T07:00:00-06:00", true, 50, "5 mph", "Patchy Fog", Some(10)),
        period("2020-03-02T09:00:00-06:00", true, 53, "5 mph", "Patchy Fog", Some(10)),
        period("2020-03-02T11:00:00-06:00", true, 58, "8 mph", "Partly Sunny", Some(15)),
        period("2020-03-02T12:00:00-06:00", true, 60, "9 mph", "Partly Sunny", Some(25)),
        period("2020-03-02T15:00:00-06:00", true, 61, "10 mph", "Sunny", Some(5)),
        period("2020-03-02T22:00:00-06:00", false, 44, "10 mph", "Chance Showers", Some(30)),
        period("2020-03-04T13:00:00-06:00", true, 55, "20 mph", "Light Snow", Some(70)),
        period("2020-03-04T23:00:00-06:00", false, 40, "10 mph", "Cloudy", Some(20))
    ]}}));
    geo(transport, &json!({"features": [
        {"properties": {"event": "Dense Fog Advisory", "onset": "2020-03-02T05:00:00-06:00", "ends": "2020-03-02T10:00:00-06:00"}},
        {"properties": {"event": "Flood Watch", "effective": "2020-03-03T00:00:00-06:00", "expires": "2020-03-04T12:00:00-06:00"}},
        {"properties": {"event": "Flood Watch", "onset": "2020-03-03T01:00:00-06:00", "ends": "2020-03-03T02:00:00-06:00"}},
        {"properties": {"event": "  ", "onset": "2020-03-02T01:00:00-06:00", "ends": "2020-03-05T02:00:00-06:00"}},
        {"properties": {"event": "No Dates"}}
    ]}));
}

fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// A part of the pre-Phase-3 core golden (the core's own `/api/weather/forecast` answers), kept as the parity
/// reference after the compatibility route was removed in Phase 6.
fn core_golden(key: &str) -> Value {
    let all: Value = serde_json::from_str(include_str!("../../tests/golden/weather_forecast_nws.json")).unwrap();
    all[key].clone()
}

impl WX {
    /// What `/api/addons/screentra.weather/public/forecast` answers (payload + stale flag).
    async fn forecast(&self, lat: &str, lon: &str, at: Instant) -> Result<(Value, bool), crate::addon_runtime::RuntimeError> {
        self.gateway.request_public(WEATHER, "forecast", &params(&[("lat", lat), ("lon", lon)]), now(), at).await.map(|r| (r.payload, r.stale))
    }
}

// ---- no helper needed -------------------------------------------------------

#[test]
fn the_bundled_manifest_parses_and_declares_only_what_weather_needs() {
    let m = weather_manifest();
    assert_eq!(m.id, WEATHER);
    // Pinned to the core release line: a packaging-only fix (0.1.13: the classic widget's unit fix) bumps the
    // add-on's patch version past the core's, because an installed version can never be replaced by different
    // contents under the same version number.  It must stay on the core's major.minor and accept this core.
    let v = crate::addon_pkg::semver::Version::parse(&m.version).unwrap();
    let core = crate::addon_pkg::semver::Version::parse(SERVER).unwrap();
    assert!(v >= core && v.major == core.major && v.minor == core.minor, "the bundled add-on follows the core release line");
    assert!(crate::addon_pkg::semver::Version::parse(m.compat.min_server_version.as_deref().unwrap()).unwrap() <= core);
    let channels = crate::addon_pkg::channels::parse_channels(&m.capabilities).unwrap();
    let mut hosts: Vec<String> = channels
        .iter()
        .filter_map(|c| match c {
            crate::addon_pkg::channels::ChannelDecl::Http(h) => Some(url::Url::parse(&h.url_template.replace(['{', '}'], "")).unwrap().host_str().unwrap().to_string()),
            _ => None,
        })
        .collect();
    hosts.sort();
    hosts.dedup();
    assert_eq!(hosts, vec![NWS.to_string(), OSM.to_string()]);
    let public: Vec<&str> = channels
        .iter()
        .filter_map(|c| match c {
            crate::addon_pkg::channels::ChannelDecl::Provider(p) if p.public => Some(p.name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(public, vec!["forecast", "lookup"]);
    let wasm = weather_files().remove("wasm/weather.wasm").expect("prebuilt provider is checked in");
    let sum = crate::addon_pkg::sha256_hex(&wasm);
    let recorded = std::fs::read_to_string(package_dir().join("../wasm.sha256")).unwrap();
    assert!(recorded.starts_with(&sum), "addon-packages/screentra-weather/wasm.sha256 must match the checked-in wasm");
}

#[test]
fn seeding_pre_approves_the_providers_and_audits_it() {
    let w = wx(Tier::FirstParty, None);
    let state = w.store.state(WEATHER).unwrap().unwrap();
    assert!(state.enabled);
    let grant = state.current_record().unwrap().grant.clone().unwrap();
    assert_eq!(grant.source, "seed");
    assert_eq!(grant.approvals, vec!["providers".to_string()], "providers pre-approved, services never");
    let approval = w.events.iter().find(|e| e.event_type == "addon.approval.grant").expect("the pre-approval is audited");
    assert_eq!(approval.outcome, "success");
    assert!(approval.detail.contains("approval=providers") && approval.detail.contains("actor=seed"), "{}", approval.detail);
}

#[tokio::test]
async fn public_channels_are_first_party_only_and_list_nothing_else() {
    // First-party: the public descriptor lists exactly the public channels and no hosts.
    let w = wx(Tier::FirstParty, None);
    let loader = w.gateway.loader();
    let addon = loader.load_active(WEATHER, now()).unwrap();
    let d = addon.public_descriptor().expect("first-party add-on with public channels");
    let names: Vec<&str> = d["channels"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["forecast", "lookup"]);
    assert_eq!(d["player_cache"], "cacheable");
    assert!(d["channels"].as_array().unwrap().iter().all(|c| c["player_cache"] == "cacheable"));
    let text = d.to_string();
    assert!(!text.contains(NWS) && !text.contains(OSM) && !text.contains("providers_approved"), "{text}");
    // A non-public channel through the public path looks unknown, even for first-party.
    let r = w.gateway.request_public(WEATHER, "forecast_latest", &BTreeMap::new(), now(), Instant::now()).await;
    assert_eq!(r.unwrap_err().code, "unknown_channel");

    // The same package signed by a *local* key: no public descriptor, public path refused, private path works.
    let local = wx(Tier::Local, None);
    let addon = local.gateway.loader().load_active(&local.id, now()).unwrap();
    assert!(addon.public_descriptor().is_none());
    let params = params(&[("lat", "35.1234"), ("lon", "-97.4321")]);
    let r = local.gateway.request_public(&local.id, "forecast", &params, now(), Instant::now()).await;
    assert_eq!(r.unwrap_err().code, "unknown_channel");
    // (the authenticated path reaches the provider stage; without a helper that is "providers off")
    let r = local.gateway.request(&local.id, "forecast", &params, now(), Instant::now()).await;
    assert_ne!(r.unwrap_err().code, "unknown_channel");
}

#[test]
fn soft_errors_and_json_media_types() {
    use super::super::gateway::{is_json_type, soft_error_code};
    assert_eq!(soft_error_code(&json!({"$error": "nws_unavailable"})).as_deref(), Some("nws_unavailable"));
    assert_eq!(soft_error_code(&json!({"$error": "a<b>c!"})).as_deref(), Some("abc"));
    assert_eq!(soft_error_code(&json!({"$error": ""})).as_deref(), Some("unknown"));
    assert_eq!(soft_error_code(&json!({"$error": "x", "daily": {}})), None, "only a bare marker is a soft error");
    assert_eq!(soft_error_code(&json!({"$error": 5})), None);
    assert_eq!(soft_error_code(&json!(["$error"])), None);
    assert!(is_json_type("application/json") && is_json_type("application/geo+json") && is_json_type("application/ld+json"));
    assert!(!is_json_type("application/+json") && !is_json_type("text/json") && !is_json_type("application/jsonx"));
}

// ---- end to end (real helper + the add-on's wasm) ---------------------------

#[tokio::test]
async fn e2e_reproduces_the_core_forecast_golden() {
    let bin = need_helper!();
    let w = wx(Tier::FirstParty, Some(bin));
    let t0 = Instant::now();

    // 1. Fresh fetch through the add-on's NWS transform.
    serve_nws(&w.transport);
    let (mut fresh, was_stale) = w.forecast("35.1234", "-97.4321", t0).await.expect("fresh weather");
    assert!(!was_stale);
    let urls: Vec<String> = w.transport.seen.lock().unwrap().iter().map(|s| s.url.clone()).collect();
    assert_eq!(
        urls,
        vec![
            "https://api.weather.gov/points/35.1234,-97.4321",
            "https://api.weather.gov/gridpoints/TST/10,10/forecast",
            "https://api.weather.gov/gridpoints/TST/10,10/forecast/hourly",
            "https://api.weather.gov/alerts/active?point=35.1234,-97.4321",
        ],
        "exactly the requests the core made"
    );
    assert!(fresh["weather_meta"]["fetched_at"].as_str().is_some_and(|s| s.ends_with("+00:00")));
    mask(&mut fresh, "/weather_meta/fetched_at");
    assert_eq!(fresh, core_golden("fresh"), "same answer as the core's forecast");

    // 2. Within the cache TTL the cached value is returned unchanged even if the upstream now fails.
    let (mut cached, _) = w.forecast("35.1234", "-97.4321", t0 + Duration::from_secs(10)).await.expect("cached weather");
    assert_eq!(w.transport.calls(), 4, "served from the gateway cache");
    mask(&mut cached, "/weather_meta/fetched_at");
    assert_eq!(cached, fresh);

    // 3. Past the TTL with a failing upstream: the provider answers a soft error, the gateway serves stale.  The
    //    widgets get the gateway flag as `r.stale` (static/js/addon-widget-host.js).
    let (mut stale, was_stale) = w.forecast("35.1234", "-97.4321", t0 + Duration::from_secs(400)).await.expect("stale weather");
    assert!(was_stale);
    mask(&mut stale, "/weather_meta/fetched_at");
    let mut core_stale = core_golden("stale");
    let meta = core_stale["weather_meta"].as_object_mut().unwrap();
    // The add-on serves the cached payload as it was fetched (`stale: false` inside it); the stale state travels
    // as the gateway flag checked above.
    assert_eq!(meta.insert("stale".into(), json!(false)), Some(json!(true)));
    assert!(meta.remove("stale_reason").is_some());
    assert_eq!(stale, core_stale);

    // 4. Never cached + failing upstream: 502 provider_unavailable (the route's JSON error).
    let e = w.forecast("12.3456", "-45.6789", t0 + Duration::from_secs(401)).await.err().expect("provider failure");
    assert_eq!((e.status, e.code), (502, "provider_unavailable"));
}

#[tokio::test]
async fn e2e_lookup_through_the_add_on() {
    let bin = need_helper!();
    let w = wx(Tier::FirstParty, Some(bin));
    // First candidate empty, the comma rewrite answers (as the core did).
    w.transport.ok_json("[]");
    w.transport.ok_json(r#"[{"name":"Denver","lat":"39.7392","lon":"-104.9903","address":{"country":"United States","state":"Colorado"}}]"#);
    let r = w.gateway.request_public(WEATHER, "lookup", &params(&[("q", "Denver CO"), ("count", "3")]), now(), Instant::now()).await.unwrap().payload;
    assert_eq!(r, json!({"results": [{"name":"Denver","latitude":39.7392,"longitude":-104.9903,"country":"United States","admin1":"Colorado","timezone":""}]}));
    let urls: Vec<String> = w.transport.seen.lock().unwrap().iter().map(|s| s.url.clone()).collect();
    assert_eq!(urls, vec![
        "https://nominatim.openstreetmap.org/search?q=Denver%20CO&limit=3&format=jsonv2&addressdetails=1",
        "https://nominatim.openstreetmap.org/search?q=Denver%2C%20CO&limit=3&format=jsonv2&addressdetails=1",
    ]);
    // Upstream down, nothing cached: 502.
    let e = w.gateway.request_public(WEATHER, "lookup", &params(&[("q", "Nowhere"), ("count", "5")]), now(), Instant::now()).await.unwrap_err();
    assert_eq!(e.status, 502);
}

#[tokio::test]
async fn e2e_the_forecast_is_published_for_the_calendar_only() {
    let bin = need_helper!();
    let w = wx(Tier::FirstParty, Some(bin));
    serve_nws(&w.transport);
    w.forecast("35.1234", "-97.4321", Instant::now()).await.expect("fresh weather");
    let (value, _) = w.gateway.bus().read(WEATHER, &w.gateway.loader().load_active(WEATHER, now()).unwrap().record.manifest_sha256, "forecast_latest").expect("published");
    assert_eq!(value["daily"]["time"], json!(["2020-03-02", "2020-03-03", "2020-03-04"]));
    assert_eq!(value["timezone"], "America/Chicago");
}
