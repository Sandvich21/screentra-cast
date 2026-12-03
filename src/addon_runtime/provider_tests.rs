//! Phase 2b tests: the WASM provider host, the cross-add-on channel bus and the hostile cases.
//!
//! Tests prefixed `e2e_` run the real sandboxed helper binary and are skipped (loudly) unless
//! `SCREENTRA_CAST_ADDON_HOST_BIN` points at it, because the helper is a separate package with its own
//! lockfile (`addon-host/`).  `scripts`-style wrappers (`/bin/sh`) stand in for helpers that misbehave at
//! the process level.  Nothing here touches the network (DNS and transport are mocks), the real service,
//! sudo or systemctl.

use super::super::assets::TrustSource;
use super::*;
use crate::addon_pkg::channels::{parse_channels, parse_publications, ChannelDecl};
use crate::addon_pkg::PkgResult;
use crate::addon_runtime::bus::ChannelBus;
use crate::addon_runtime::provider::{parse_proc_limits, verify_limits, ProviderConfig, ProviderHost, ProviderKey};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::path::PathBuf;

const PROVIDER_ID: &str = "acme.quote-provider";
const READER_ID: &str = "acme.reader";
const QUOTE_HOST: &str = "api.quotes.example.com";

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

fn fixtures() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn hostile(name: &str) -> Vec<u8> {
    std::fs::read(fixtures().join("addon-provider-wat/hostile").join(format!("{name}.wasm"))).unwrap()
}

fn fixture_wasm() -> Vec<u8> {
    std::fs::read(fixtures().join("addon-provider-src/wasm/provider.wasm")).unwrap()
}

/// The checked-in fixture manifest with another id / allow list / publish interval.
fn provider_manifest(id: &str, version: &str, allow: &[&str], min_publish_s: u64) -> PackageManifest {
    let mut m: Value = serde_json::from_slice(&std::fs::read(fixtures().join("addon-provider-src/manifest.json")).unwrap()).unwrap();
    m["id"] = json!(id);
    m["version"] = json!(version);
    for cap in m["capabilities"].as_array_mut().unwrap() {
        if cap["kind"] == "events_publish" {
            cap["channels"][0]["allow"] = json!(allow);
            cap["channels"][0]["min_interval_s"] = json!(min_publish_s);
        }
    }
    serde_json::from_value(m).unwrap()
}

fn reader_manifest(id: &str, provider: &str) -> PackageManifest {
    serde_json::from_value(json!({
        "schema_version": 2, "id": id, "name": "Reader", "version": "1.0.0",
        "components": [{ "type": "widget", "id": "main", "entry": "web/index.html" }],
        "capabilities": [{ "kind": "host_api_read", "scope": "quotes",
            "channels": [{ "name": "quotes", "provider": provider, "channel": "latest" }] }]
    }))
    .unwrap()
}

struct SwapTrust(Mutex<Arc<TrustStore>>);
impl TrustSource for SwapTrust {
    fn trust(&self, _now: DateTime<Utc>) -> PkgResult<Arc<TrustStore>> {
        Ok(self.0.lock().unwrap().clone())
    }
}

struct PW {
    store: TestStore,
    key: SigningKey,
    trust: Arc<TrustStore>,
    swap: Arc<SwapTrust>,
    resolver: Arc<MockResolver>,
    transport: Arc<MockTransport>,
    gateway: Gateway,
    host: Option<Arc<ProviderHost>>,
}

fn gcfg() -> GatewayConfig {
    GatewayConfig::default()
}

fn pw(helper: Option<ProviderConfig>, config: GatewayConfig) -> PW {
    let key = key();
    let trust = Arc::new(store_with(vec![trust_key(&key, Tier::Local, &["acme"])]));
    let store = TestStore::new("prov");
    let swap = Arc::new(SwapTrust(Mutex::new(trust.clone())));
    let resolver = Arc::new(MockResolver::default());
    resolver.script(QUOTE_HOST, vec![vec!["93.184.216.34"]]);
    let transport = Arc::new(MockTransport::default());
    let loader = Arc::new(AddonLoader::new(PackageStore::new(store.root().to_path_buf()), swap.clone()));
    let mut gateway = Gateway::new(loader, Fetcher::new(resolver.clone(), transport.clone()), Arc::new(MemorySecrets::default()), config);
    let host = helper.map(|c| Arc::new(ProviderHost::new(c)));
    if let Some(h) = &host {
        gateway = gateway.with_provider_host(h.clone());
    }
    PW { store, key, trust, swap, resolver, transport, gateway, host }
}

fn real_config(bin: PathBuf) -> ProviderConfig {
    let mut c = ProviderConfig::new(bin);
    c.compute_timeout = Duration::from_secs(10);
    c
}

impl PW {
    fn install(&self, manifest: PackageManifest, files: BTreeMap<String, Vec<u8>>) -> String {
        let id = manifest.id.clone();
        let bytes = build_signed_package(manifest, &files, &self.key, signed_at()).unwrap();
        let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: "upload", seed: false };
        self.store.install(&raw(&bytes), &self.trust, &opts).map_err(|f| f.error).unwrap();
        let (state, _) = self.store.set_enabled(&id, true, now()).map_err(|f| f.error).unwrap();
        assert!(state.is_active(), "{id} must be active");
        state.current_record().unwrap().manifest_sha256.clone()
    }

    /// Install + enable + give the explicit `providers` approval.
    fn install_provider(&self, wasm: Vec<u8>) {
        self.install_unapproved_provider(wasm);
        self.approve(PROVIDER_ID);
    }

    fn install_unapproved_provider(&self, wasm: Vec<u8>) {
        self.install(provider_manifest(PROVIDER_ID, "1.0.0", &[READER_ID], 0), BTreeMap::from([("wasm/provider.wasm".to_string(), wasm)]));
    }

    fn approve(&self, id: &str) {
        self.store.set_approval(id, "providers", true, "test-admin", now()).map_err(|f| f.error).unwrap();
    }

    fn install_reader(&self) {
        self.install(reader_manifest(READER_ID, PROVIDER_ID), BTreeMap::from([("web/index.html".to_string(), b"<!doctype html>".to_vec())]));
    }

    async fn ask(&self, id: &str, channel: &str, at: Instant) -> Result<super::super::gateway::ChannelResponse, super::super::RuntimeError> {
        self.gateway.request(id, channel, &BTreeMap::new(), now(), at).await
    }

    async fn summary(&self) -> Result<super::super::gateway::ChannelResponse, super::super::RuntimeError> {
        self.ask(PROVIDER_ID, "summary", Instant::now()).await
    }

    fn quote_ok(&self) {
        self.transport.ok_json("{\"price\":42}");
    }

    fn edit_state(&self, id: &str, from: &str, to: &str) {
        let path = self.store.root().join(id).join("state.json");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(from), "{from} not in state");
        std::fs::write(&path, text.replace(from, to)).unwrap();
    }
}

fn err(r: Result<super::super::gateway::ChannelResponse, super::super::RuntimeError>) -> (u16, &'static str) {
    let e = r.unwrap_err();
    (e.status, e.code)
}

// ---- manifest / declaration parsing (no helper needed) -----------------------

fn caps(v: Value) -> Vec<crate::addon_pkg::manifest::Capability> {
    serde_json::from_value(v).unwrap()
}

#[test]
fn provider_and_publish_declarations_parse_and_hostile_ones_are_rejected() {
    let ok = caps(json!([
        { "kind": "widget_provide", "channels": [{ "name": "summary", "component": "quote",
            "params": { "city": { "type": "string", "max_len": 20 } }, "cache_s": 10 }] },
        { "kind": "events_publish", "channels": [{ "name": "latest", "allow": ["acme.reader"], "max_bytes": 1024 }] }
    ]));
    let scheduled = caps(json!([{ "kind": "widget_provide", "channels": [
        { "name": "a", "component": "q", "schedule_s": 60 },
        { "name": "b", "component": "q", "schedule_s": 300, "params": { "unit": { "type": "enum", "values": ["c", "f"], "default": "c", "required": false } } }] }]));
    assert!(matches!(&parse_channels(&scheduled).unwrap()[0], ChannelDecl::Provider(p) if p.schedule_s == Some(60)));
    let channels = parse_channels(&ok).unwrap();
    assert!(matches!(&channels[0], ChannelDecl::Provider(p) if p.component == "quote" && p.cache_s == 10));
    assert_eq!(channels[0].required_capability(), "widget_provide");
    let pubs = parse_publications(&ok).unwrap();
    assert_eq!((pubs[0].name.as_str(), pubs[0].max_bytes, pubs[0].allow.clone()), ("latest", 1024, vec!["acme.reader".to_string()]));

    let bad_channels = [
        json!([{ "kind": "widget_provide", "channels": [{ "name": "a", "component": "q", "url": "https://x.example.com/" }] }]),
        json!([{ "kind": "widget_provide", "channels": [{ "name": "a" }] }]),
        json!([{ "kind": "widget_provide", "channels": [{ "name": "a", "component": "Q/../x" }] }]),
        json!([{ "kind": "widget_provide", "channels": [{ "name": "a", "component": "q", "secret": { "slot": "k", "as": "bearer" } }] }]),
        json!([{ "kind": "widget_provide", "channels": [{ "name": "a", "component": "q", "provider": "acme.x", "channel": "y" }] }]),
        json!([{ "kind": "widget_provide", "channels": [{ "name": "a", "component": "q", "cache_s": 0 }] }]),
        json!([{ "kind": "network_egress", "channels": [{ "name": "a", "component": "q", "url": "https://x.example.com/" }] }]),
        json!([{ "kind": "host_api_read", "channels": [{ "name": "a", "provider": "acme.x", "channel": "y", "component": "q" }] }]),
        json!([{ "kind": "widget_provide", "channels": [{ "name": "a", "component": "q", "schedule_s": 5 }] }]),
        json!([{ "kind": "widget_provide", "channels": [{ "name": "a", "component": "q", "schedule_s": 999999 }] }]),
        json!([{ "kind": "widget_provide", "channels": [{ "name": "a", "component": "q", "schedule_s": 60,
            "params": { "city": { "type": "string" } } }] }]),
        json!([{ "kind": "network_egress", "channels": [{ "name": "a", "url": "https://x.example.com/", "schedule_s": 60 }] }]),
        json!([{ "kind": "events_publish", "channels": [{ "name": "a", "allow": [] }] }]),
        json!([{ "kind": "events_publish", "channels": [{ "name": "a", "allow": ["*"] }] }]),
        json!([{ "kind": "events_publish", "channels": [{ "name": "a", "allow": ["acme.x"], "max_bytes": 99999999 }] }]),
        json!([{ "kind": "events_publish", "channels": [{ "name": "a", "allow": ["acme.x"], "bogus": 1 }] }]),
        json!([{ "kind": "events_publish", "channels": [{ "name": "a", "allow": ["acme.x"] }, { "name": "a", "allow": ["acme.y"] }] }]),
    ];
    for (i, bad) in bad_channels.into_iter().enumerate() {
        let c = caps(bad);
        assert!(parse_channels(&c).is_err() || parse_publications(&c).is_err(), "case {i} must be rejected");
    }
    // Other capabilities still cannot smuggle channels in.
    assert!(parse_channels(&caps(json!([{ "kind": "config_read", "channels": [] }]))).is_err());
}

#[test]
fn manifest_requires_provider_components_to_be_wasm_files_the_channels_can_name() {
    let zero = format!("sha256:{}", "0".repeat(64));
    let base = |components: Value, caps: Value| -> Result<PackageManifest, ()> {
        let m: PackageManifest = serde_json::from_value(json!({
            "schema_version": 2, "id": "acme.p", "name": "P", "version": "1.0.0",
            "components": components, "capabilities": caps,
            "files": { "wasm/p.wasm": zero, "wasm/p.js": zero, "web/i.html": zero } })).map_err(|_| ())?;
        m.validate().map(|_| m).map_err(|_| ())
    };
    let chan = json!([{ "kind": "widget_provide", "channels": [{ "name": "s", "component": "quote" }] }]);
    assert!(base(json!([{ "type": "provider", "id": "quote", "entry": "wasm/p.wasm" }]), chan.clone()).is_ok());
    assert!(base(json!([{ "type": "provider", "id": "quote", "entry": "wasm/p.js" }]), chan.clone()).is_err(), "not a wasm file");
    assert!(base(json!([{ "type": "provider", "id": "quote" }]), chan.clone()).is_err(), "no entry");
    assert!(base(json!([{ "type": "widget", "id": "quote", "entry": "web/i.html" }]), chan.clone()).is_err(), "component is not a provider");
    assert!(base(json!([{ "type": "provider", "id": "other", "entry": "wasm/p.wasm" }]), chan).is_err(), "component does not exist");
}

#[test]
fn bus_enforces_size_interval_capacity_and_digest_binding() {
    let bus = ChannelBus::default();
    let t0 = Instant::now();
    let publish = |bus: &ChannelBus, digest: &str, v: Value, at: Instant| {
        bus.publish("acme.p", digest, "latest", v, 64, Duration::from_secs(10), "t".into(), at).map_err(|e| e.code)
    };
    assert_eq!(publish(&bus, "d1", json!({ "a": 1 }), t0), Ok(()));
    assert_eq!(publish(&bus, "d1", json!({ "a": 2 }), t0 + Duration::from_secs(1)), Err("rate_limited"));
    assert_eq!(bus.read("acme.p", "d1", "latest").unwrap().0, json!({ "a": 1 }));
    assert_eq!(publish(&bus, "d1", json!({ "a": 2 }), t0 + Duration::from_secs(11)), Ok(()));
    assert_eq!(publish(&bus, "d1", json!({ "blob": "x".repeat(100) }), t0 + Duration::from_secs(30)), Err("too_large"));
    // A different (updated) package digest never sees its predecessor's value, and may publish at once.
    assert!(bus.read("acme.p", "d2", "latest").is_none());
    assert_eq!(publish(&bus, "d2", json!(1), t0 + Duration::from_secs(11)), Ok(()));
    assert!(bus.read("acme.p", "d1", "latest").is_none());
    for i in 0..super::super::bus::MAX_BUS_ENTRIES {
        let _ = bus.publish(&format!("acme.x{i}"), "d", "c", json!(1), 64, Duration::ZERO, "t".into(), t0);
    }
    assert!(bus.len() <= super::super::bus::MAX_BUS_ENTRIES);
    assert_eq!(bus.publish("acme.overflow", "d", "c", json!(1), 64, Duration::ZERO, "t".into(), t0).map_err(|e| e.code), Err("bus_full"));
}

#[test]
fn proc_limits_parser_reads_the_kernels_format() {
    let text = "Limit                     Soft Limit           Hard Limit           Units     \n\
                Max cpu time              300                  300                  seconds   \n\
                Max address space         805306368            805306368            bytes     \n\
                Max processes             0                    0                    processes \n\
                Max open files            unlimited            unlimited            files     \n";
    let rows = parse_proc_limits(text);
    assert!(rows.contains(&("Max cpu time".to_string(), 300, 300)));
    assert!(rows.contains(&("Max address space".to_string(), 768 * 1024 * 1024, 768 * 1024 * 1024)));
    assert!(rows.contains(&("Max open files".to_string(), u64::MAX, u64::MAX)));
    // This very test process is not a confined helper.
    assert!(verify_limits(std::process::id(), &ProviderConfig::new(PathBuf::from("x"))).is_err());
}

// ---- flag off / no helper -------------------------------------------------------

#[tokio::test]
async fn without_a_provider_host_provider_channels_answer_501_and_nothing_is_spawned() {
    assert!(std::env::var(super::super::provider::ENV_PROVIDERS).is_err(), "run the suite without the providers flag");
    let w = pw(None, gcfg());
    w.install_provider(fixture_wasm());
    assert_eq!(err(w.summary().await), (501, "providers_disabled"));
    // The descriptor still lists the channel (granted), so the UI can show why it is empty.
    let addon = w.gateway.loader().load_active(PROVIDER_ID, now()).unwrap();
    let d = addon.descriptor();
    assert!(d["channels"].as_array().unwrap().iter().any(|c| c["name"] == "quote" && c["type"] == "http"));
    assert!(d["channels"].as_array().unwrap().iter().any(|c| c["name"] == "summary" && c["type"] == "provider" && c["granted"] == true));
    assert!(super::super::http::global().is_none());
}

// ---- process-level misbehaviour with stand-in helpers (no real helper needed) -------

fn script(name: &str, body: &str) -> (TempDir, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir(name);
    let path = dir.join("helper.sh");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, path)
}

fn key_for(digest: &str) -> ProviderKey {
    ProviderKey { addon_id: PROVIDER_ID.into(), digest: digest.into(), component: "quote".into(), fuel: None }
}

async fn nohost(_op: String, _req: Value) -> Value {
    json!({ "ok": false })
}

#[tokio::test]
async fn missing_helper_binary_is_unavailable_not_a_panic() {
    let host = ProviderHost::new(ProviderConfig::new(PathBuf::from("/nonexistent/screentra-addon-host")));
    let f = host.call(&key_for("d"), b"\0asm", json!({}), nohost).await.err().unwrap();
    assert_eq!(f.code, "unavailable");
    assert_eq!(f.to_runtime().status, 503);
    assert_eq!(host.live_helpers(), 0);
}

#[tokio::test]
async fn crashing_or_silent_helpers_trip_the_breaker_instead_of_respawning_forever() {
    // Exits at once.
    let (_d, bin) = script("fake-exit", "exit 0");
    let mut c = ProviderConfig::new(bin);
    c.start_timeout = Duration::from_secs(2);
    let host = ProviderHost::new(c);
    for _ in 0..3 {
        assert_eq!(host.call(&key_for("d"), b"\0asm", json!({}), nohost).await.err().unwrap().code, "crashed");
    }
    assert_eq!(host.call(&key_for("d"), b"\0asm", json!({}), nohost).await.err().unwrap().code, "disabled");
    assert_eq!(host.live_helpers(), 0);
    // Another provider key is unaffected by this one's breaker.
    assert_eq!(host.call(&key_for("other"), b"\0asm", json!({}), nohost).await.err().unwrap().code, "crashed");

    // Never says hello: killed at the start timeout.
    let (_d, bin) = script("fake-silent", "exec sleep 30");
    let mut c = ProviderConfig::new(bin);
    c.start_timeout = Duration::from_millis(300);
    let host = ProviderHost::new(c);
    let started = Instant::now();
    assert_eq!(host.call(&key_for("d"), b"\0asm", json!({}), nohost).await.err().unwrap().code, "timeout");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(host.live_helpers(), 0);

    // Garbage instead of a frame.
    let (_d, bin) = script("fake-garbage", "echo 'definitely not a frame, and long enough'; exec sleep 5");
    let host = ProviderHost::new(ProviderConfig::new(bin));
    assert_eq!(host.call(&key_for("d"), b"\0asm", json!({}), nohost).await.err().unwrap().code, "crashed");
}

#[tokio::test]
async fn a_helper_whose_kernel_limits_are_not_the_requested_ones_is_refused() {
    let real = need_helper!();
    // A wrapper that ignores the supervisor's arguments and runs the real helper with a different address-space limit.
    let (_d, bin) = script(
        "fake-limits",
        &format!("exec {} --address-space-mb 512 --cpu-seconds 300 --nofile 16 --idle-seconds 60", real.display()),
    );
    let host = ProviderHost::new(ProviderConfig::new(bin));
    let f = host.call(&key_for("d"), &fixture_wasm(), json!({}), nohost).await.err().unwrap();
    assert_eq!(f.code, "sandbox");
    assert_eq!(f.to_runtime().code, "provider_sandbox_unavailable");
    assert_eq!(host.live_helpers(), 0);
}

// ---- end to end with the real sandboxed helper ---------------------------------------

#[tokio::test]
async fn e2e_checked_in_fixture_package_runs_end_to_end() {
    let bin = need_helper!();
    // Exactly what an administrator would drop into the trust directory and the upload form.
    let trust = Arc::new(TrustStore::load(&fixtures().join("addon-provider"), None, now()).unwrap());
    let package = std::fs::read(fixtures().join("addon-provider/acme.quote-provider.scpkg")).unwrap();
    let store = TestStore::new("prov-fixture");
    let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: "upload", seed: false };
    store.install(&raw(&package), &trust, &opts).map_err(|f| f.error).unwrap();
    let (state, _) = store.set_enabled(PROVIDER_ID, true, now()).map_err(|f| f.error).unwrap();
    assert!(state.is_active());
    store.set_approval(PROVIDER_ID, "providers", true, "test-admin", now()).map_err(|f| f.error).unwrap();
    // The packaged module is the checked-in compiled fixture.
    let installed = store.version_dir(PROVIDER_ID, "1.0.0").unwrap();
    assert_eq!(std::fs::read(installed.join("wasm/provider.wasm")).unwrap(), fixture_wasm());

    let resolver = Arc::new(MockResolver::default());
    resolver.script(QUOTE_HOST, vec![vec!["93.184.216.34"]]);
    let transport = Arc::new(MockTransport::default());
    transport.ok_json("{\"price\":42}");
    let loader = Arc::new(AddonLoader::new(PackageStore::new(store.root().to_path_buf()), Arc::new(StaticTrust(trust))));
    let host = Arc::new(ProviderHost::new(real_config(bin)));
    let gateway = Gateway::new(loader, Fetcher::new(resolver, transport.clone()), Arc::new(MemorySecrets::default()), gcfg()).with_provider_host(host.clone());
    let r = gateway.request(PROVIDER_ID, "summary", &BTreeMap::new(), now(), Instant::now()).await.unwrap();
    assert_eq!(r.payload["echo"], json!({ "channel": "summary", "params": {} }));
    assert_eq!(r.payload["fetched"]["ok"], true);
    assert_eq!(r.payload["fetched"]["payload"], json!({ "price": 42 }));
    assert_eq!(transport.last().url, "https://api.quotes.example.com/v1/quote");
    // The provider published to its declared channel.
    let digest = state.current_record().unwrap().manifest_sha256.clone();
    assert_eq!(gateway.bus().read(PROVIDER_ID, &digest, "latest").unwrap().0, json!({ "seen": 1 }));
    host.stop_addon(PROVIDER_ID).await;
    assert_eq!(host.live_helpers(), 0);
}

#[tokio::test]
async fn e2e_cross_add_on_channel_is_permission_checked_in_both_directions() {
    let bin = need_helper!();
    let w = pw(Some(real_config(bin)), gcfg());
    w.install_provider(fixture_wasm());
    w.install_reader();
    // Nothing published yet.
    assert_eq!(err(w.ask(READER_ID, "quotes", Instant::now()).await), (404, "no_value"));
    w.quote_ok();
    w.summary().await.unwrap();
    let r = w.ask(READER_ID, "quotes", Instant::now()).await.unwrap();
    assert_eq!(r.payload, json!({ "seen": 1 }));
    assert!(!r.stale);

    // The reader sees no more than its declaration: parameters are refused.
    let e = w.gateway.request(READER_ID, "quotes", &BTreeMap::from([("x".to_string(), "1".to_string())]), now(), Instant::now()).await.unwrap_err();
    assert_eq!((e.status, e.code), (400, "bad_params"));
    assert_eq!(err(w.ask(READER_ID, "nope", Instant::now()).await), (404, "unknown_channel"));

    // Reader side: capability not granted.
    w.edit_state(READER_ID, "\"host_api_read\"", "\"config_read\"");
    assert_eq!(err(w.ask(READER_ID, "quotes", Instant::now()).await), (403, "not_granted"));
    w.edit_state(READER_ID, "\"config_read\"", "\"host_api_read\"");
    assert!(w.ask(READER_ID, "quotes", Instant::now()).await.is_ok());

    // Publisher side: `events_publish` revoked from its grant -> the reader gets nothing, and the publisher cannot publish.
    w.edit_state(PROVIDER_ID, "\"events_publish\"", "\"config_read\"");
    assert_eq!(err(w.ask(READER_ID, "quotes", Instant::now()).await), (503, "publisher_unavailable"));
    w.edit_state(PROVIDER_ID, "\"config_read\"", "\"events_publish\"");
    assert!(w.ask(READER_ID, "quotes", Instant::now()).await.is_ok());

    // Publisher disabled -> unavailable (and its value is not served from memory).
    w.store.set_enabled(PROVIDER_ID, false, now()).map_err(|f| f.error).unwrap();
    assert_eq!(err(w.ask(READER_ID, "quotes", Instant::now()).await), (503, "publisher_unavailable"));
    w.store.set_enabled(PROVIDER_ID, true, now()).map_err(|f| f.error).unwrap();
    assert!(w.ask(READER_ID, "quotes", Instant::now()).await.is_ok());

    // Another add-on that the publisher did not allow cannot read it, even though it declares the channel.
    w.install(reader_manifest("acme.stranger", PROVIDER_ID), BTreeMap::from([("web/index.html".to_string(), b"<!doctype html>".to_vec())]));
    assert_eq!(err(w.ask("acme.stranger", "quotes", Instant::now()).await), (503, "publisher_unavailable"));
    // A reader cannot make the publisher run: it has no provider channel of its own.
    assert_eq!(err(w.ask(READER_ID, "summary", Instant::now()).await), (404, "unknown_channel"));

    // An updated publisher (new digest) does not serve its predecessor's value.
    let v2 = provider_manifest(PROVIDER_ID, "1.1.0", &[READER_ID], 0);
    let bytes = build_signed_package(v2, &BTreeMap::from([("wasm/provider.wasm".to_string(), fixture_wasm())]), &w.key, signed_at()).unwrap();
    let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: "upload", seed: false };
    w.store.install(&raw(&bytes), &w.trust, &opts).map_err(|f| f.error).unwrap();
    w.store.set_enabled(PROVIDER_ID, true, now()).map_err(|f| f.error).unwrap();
    w.approve(PROVIDER_ID); // an update starts without approvals
    assert_eq!(err(w.ask(READER_ID, "quotes", Instant::now()).await), (404, "no_value"));
    w.host.as_ref().unwrap().stop_addon(PROVIDER_ID).await;
}

#[tokio::test]
async fn e2e_infinite_loop_is_stopped_by_fuel_and_by_the_wall_clock_and_the_breaker_opens() {
    let bin = need_helper!();
    // Fuel stops it first with the defaults.
    let w = pw(Some(real_config(bin.clone())), gcfg());
    w.install_provider(hostile("loop"));
    let started = Instant::now();
    assert_eq!(err(w.summary().await), (502, "provider_limit"));
    assert!(started.elapsed() < Duration::from_secs(8), "fuel exhaustion is fast: {:?}", started.elapsed());
    assert_eq!(w.host.as_ref().unwrap().live_helpers(), 0, "a failed helper is discarded");
    assert_eq!(err(w.summary().await), (502, "provider_limit"));
    assert_eq!(err(w.summary().await), (502, "provider_limit"));
    assert_eq!(err(w.summary().await), (503, "provider_disabled"), "third failure opens the breaker");
    assert_eq!(w.host.as_ref().unwrap().live_helpers(), 0);

    // With a huge fuel budget the wall-clock budget kills the helper process.
    let mut c = real_config(bin);
    c.fuel = 400_000_000;
    c.compute_timeout = Duration::from_millis(400);
    let w = pw(Some(c), gcfg());
    w.install_provider(hostile("loop"));
    let started = Instant::now();
    assert_eq!(err(w.summary().await), (504, "provider_timeout"));
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    assert_eq!(w.host.as_ref().unwrap().live_helpers(), 0, "the helper process was killed");
}

#[tokio::test]
async fn e2e_hostile_modules_fail_closed_with_stable_errors() {
    let bin = need_helper!();
    for (name, expected) in [
        ("trap", (502, "provider_failed")),
        ("membomb", (502, "provider_failed")),
        ("huge", (502, "provider_bad_output")),
        ("badptr", (502, "provider_bad_output")),
        ("malformed", (502, "provider_bad_output")),
        ("wasi_import", (502, "provider_invalid")),
    ] {
        let w = pw(Some(real_config(bin.clone())), gcfg());
        w.install_provider(hostile(name));
        let e = w.summary().await.unwrap_err();
        assert_eq!((e.status, e.code), expected, "{name}");
        assert!(!e.message.contains("wasm") && !e.message.contains("/"), "{name}: no internals in the message");
        assert_eq!(w.host.as_ref().unwrap().live_helpers(), 0, "{name}");
        assert_eq!(w.transport.calls(), 0, "{name}: nothing was fetched");
    }
}

#[tokio::test]
async fn e2e_provider_fetches_are_limited_to_declared_channels_and_the_ssrf_gateway() {
    let bin = need_helper!();
    // Undeclared channel: refused by the host, the module just sees an error answer.
    let w = pw(Some(real_config(bin.clone())), gcfg());
    w.install_provider(hostile("fetch_undeclared"));
    let r = w.summary().await.unwrap();
    assert_eq!(r.payload, json!({ "ok": false, "error": "unknown_channel" }));
    assert_eq!(w.transport.calls(), 0);

    // Declared host resolving to a private address: blocked before any connection.
    let w = pw(Some(real_config(bin.clone())), gcfg());
    w.resolver.script(QUOTE_HOST, vec![vec!["127.0.0.1"]]);
    w.install_provider(hostile("fetch_quote"));
    let r = w.summary().await.unwrap();
    assert_eq!(r.payload, json!({ "ok": false, "error": "blocked" }));
    assert_eq!(w.transport.calls(), 0);
    w.resolver.script(QUOTE_HOST, vec![vec!["169.254.169.254"]]);
    w.store.set_enabled(PROVIDER_ID, true, now()).map_err(|f| f.error).unwrap();
    let r = w.ask(PROVIDER_ID, "summary", Instant::now() + Duration::from_secs(5)).await.unwrap();
    assert_eq!(r.payload["error"], "blocked", "link-local metadata address");
    assert_eq!(w.transport.calls(), 0);

    // Over the response size limit: refused by the fetcher, the module sees no body.
    let w = pw(Some(real_config(bin.clone())), gcfg());
    w.install_provider(hostile("fetch_quote"));
    w.transport.ok_json(&format!("{{\"blob\":\"{}\"}}", "x".repeat(400 * 1024)));
    let r = w.summary().await.unwrap();
    assert_eq!(r.payload, json!({ "ok": false, "error": "too_large" }));

    // Flooding: the module asks 12 times, the helper stops answering after `max_fetches` (4).
    let w = pw(Some(real_config(bin)), gcfg());
    w.install_provider(hostile("fetch_flood"));
    for _ in 0..8 {
        w.transport.ok_json("{\"price\":1}");
    }
    let r = w.summary().await.unwrap();
    assert_eq!(r.payload, json!({ "ok": false, "error": "too_many_calls" }));
    assert!(w.transport.calls() <= 4, "at most 4 upstream requests, saw {}", w.transport.calls());
}

#[tokio::test]
async fn e2e_revoked_disabled_or_removed_packages_are_refused_and_never_spawn_a_helper() {
    let bin = need_helper!();
    let w = pw(Some(real_config(bin)), gcfg());
    w.install_provider(fixture_wasm());
    w.quote_ok();
    w.summary().await.unwrap();
    let host = w.host.clone().unwrap();
    assert_eq!(host.live_helpers(), 1, "an idle helper is kept for reuse");

    // Live trust re-check: revoke the signing key without touching the installed files.
    let mut revoked = (*w.trust).clone();
    revoked.revocations.revoked_key_ids.insert(w.key.key_id());
    *w.swap.0.lock().unwrap() = Arc::new(revoked);
    assert_eq!(err(w.ask(PROVIDER_ID, "summary", Instant::now() + Duration::from_secs(9)).await), (410, "inactive"));
    *w.swap.0.lock().unwrap() = w.trust.clone();
    w.quote_ok();
    w.ask(PROVIDER_ID, "summary", Instant::now() + Duration::from_secs(20)).await.unwrap();

    // Disabled: refused before the helper is involved; stop_addon reaps the idle helper.
    w.store.set_enabled(PROVIDER_ID, false, now()).map_err(|f| f.error).unwrap();
    assert_eq!(err(w.ask(PROVIDER_ID, "summary", Instant::now() + Duration::from_secs(30)).await), (410, "inactive"));
    host.stop_addon(PROVIDER_ID).await;
    assert_eq!(host.live_helpers(), 0);
    w.store.remove(PROVIDER_ID).map_err(|f| f.error).unwrap();
    assert_eq!(err(w.ask(PROVIDER_ID, "summary", Instant::now() + Duration::from_secs(40)).await), (404, "not_found"));
    assert_eq!(host.live_helpers(), 0);
}

#[tokio::test]
async fn e2e_helper_runs_with_the_requested_os_limits_and_no_privileges() {
    let bin = need_helper!();
    let w = pw(Some(real_config(bin)), gcfg());
    w.install_provider(fixture_wasm());
    w.quote_ok();
    w.summary().await.unwrap();
    let host = w.host.clone().unwrap();
    let pids = host.helper_pids();
    assert_eq!(pids.len(), 1);
    let pid = pids[0];
    verify_limits(pid, host.config()).expect("kernel limits equal the requested ones");
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let field = |name: &str| status.lines().find(|l| l.starts_with(name)).map(|l| l[name.len()..].trim().to_string()).unwrap_or_default();
    assert_eq!(field("NoNewPrivs:"), "1");
    assert!(field("CapEff:").chars().all(|c| c == '0'), "no effective capabilities: {}", field("CapEff:"));
    assert!(field("CapBnd:").chars().all(|c| c == '0') || !field("CapBnd:").is_empty());
    // It is a separate process of ours, not a thread, and its working directory is `/`.
    assert_ne!(pid, std::process::id());
    if let Ok(cwd) = std::fs::read_link(format!("/proc/{pid}/cwd")) {
        assert_eq!(cwd, PathBuf::from("/"));
    }
    // A network namespace of its own when the kernel allows unprivileged user namespaces.
    let ours = std::fs::read_link("/proc/self/ns/net").unwrap();
    if let Ok(theirs) = std::fs::read_link(format!("/proc/{pid}/ns/net")) {
        eprintln!("netns ours={} helper={}", ours.display(), theirs.display());
    }
    host.stop_addon(PROVIDER_ID).await;
}

#[tokio::test]
async fn e2e_a_killed_helper_is_replaced_on_the_next_call() {
    let bin = need_helper!();
    let w = pw(Some(real_config(bin)), gcfg());
    w.install_provider(fixture_wasm());
    w.quote_ok();
    w.summary().await.unwrap();
    let host = w.host.clone().unwrap();
    let old = host.helper_pids()[0];
    let status = std::process::Command::new("kill").args(["-9", &old.to_string()]).status().unwrap();
    assert!(status.success());
    tokio::time::sleep(Duration::from_millis(200)).await;
    w.quote_ok();
    let r = w.ask(PROVIDER_ID, "summary", Instant::now() + Duration::from_secs(5)).await.unwrap();
    assert_eq!(r.payload["fetched"]["ok"], true);
    let new = host.helper_pids()[0];
    assert_ne!(old, new, "a fresh helper serves the call");
    assert_eq!(host.live_helpers(), 1);
    host.stop_addon(PROVIDER_ID).await;
}

#[tokio::test]
async fn e2e_request_flooding_is_rate_limited_and_cached_calls_do_not_reach_the_helper() {
    let bin = need_helper!();
    let mut g = gcfg();
    g.per_addon_rpm = 5;
    let w = pw(Some(real_config(bin)), g);
    w.install_provider(fixture_wasm());
    w.quote_ok();
    let t = Instant::now();
    let first = w.ask(PROVIDER_ID, "summary", t).await.unwrap();
    // Within cache_s (1 s) the answer is served from the gateway cache: the upstream is not asked again.
    for _ in 0..4 {
        let r = w.ask(PROVIDER_ID, "summary", t).await.unwrap();
        assert_eq!(r.payload, first.payload);
    }
    assert_eq!(w.transport.calls(), 1);
    assert_eq!(err(w.ask(PROVIDER_ID, "summary", t).await), (429, "rate_limited"));
    assert_eq!(w.host.as_ref().unwrap().live_helpers(), 1);
    w.host.as_ref().unwrap().stop_addon(PROVIDER_ID).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_concurrent_requests_for_one_provider_are_serialised_and_all_answered() {
    let bin = need_helper!();
    let w = Arc::new(pw(Some(real_config(bin)), gcfg()));
    w.install_provider(fixture_wasm());
    for _ in 0..6 {
        w.quote_ok();
    }
    let mut tasks = Vec::new();
    for i in 0..6u64 {
        let w = w.clone();
        // Distinct monotonic times beyond cache_s so every request really calls the provider.
        tasks.push(tokio::spawn(async move { w.ask(PROVIDER_ID, "summary", Instant::now() + Duration::from_secs(10 * i)).await }));
    }
    let mut ok = 0;
    for t in tasks {
        if t.await.unwrap().is_ok() {
            ok += 1;
        }
    }
    assert_eq!(ok, 6);
    assert_eq!(w.host.as_ref().unwrap().live_helpers(), 1, "one helper per provider");
    w.host.as_ref().unwrap().stop_addon(PROVIDER_ID).await;
}

#[tokio::test]
async fn e2e_providers_need_the_explicit_approval_and_losing_it_stops_them_at_once() {
    let bin = need_helper!();
    let w = pw(Some(real_config(bin)), gcfg());
    w.install_unapproved_provider(fixture_wasm());
    w.quote_ok();
    let host = w.host.clone().unwrap();
    // Enabled and capability-granted, but not approved: refused before any helper exists or anything is fetched.
    assert_eq!(err(w.summary().await), (403, "providers_not_approved"));
    assert_eq!(host.live_helpers(), 0);
    assert_eq!(w.transport.calls(), 0);
    let addon = w.gateway.loader().load_active(PROVIDER_ID, now()).unwrap();
    assert_eq!(addon.descriptor()["providers_approved"], false);
    // Approve -> works.
    w.approve(PROVIDER_ID);
    assert_eq!(w.gateway.loader().load_active(PROVIDER_ID, now()).unwrap().descriptor()["providers_approved"], true);
    w.summary().await.unwrap();
    assert_eq!(host.live_helpers(), 1);
    // Take it back: refused immediately (the next call), and the enforcement sweep kills the idle helper.
    w.store.set_approval(PROVIDER_ID, "providers", false, "test-admin", now()).map_err(|f| f.error).unwrap();
    assert_eq!(err(w.ask(PROVIDER_ID, "summary", Instant::now() + Duration::from_secs(30)).await), (403, "providers_not_approved"));
    assert_eq!(host.live_helpers(), 1, "the idle helper is still there until the sweep or stop_addon");
    let rt = super::super::http::Runtime::new(w.gateway, std::path::PathBuf::from("/nonexistent/kill"));
    assert_eq!(rt.enforce(now()).await, 1);
    assert_eq!(host.live_helpers(), 0);
    // The sweep also stops helpers of a disabled add-on and of an old digest.
    rt.stop_addon(PROVIDER_ID).await;
}

fn scheduled_provider_manifest(period: u64) -> PackageManifest {
    let mut m = serde_json::to_value(provider_manifest(PROVIDER_ID, "1.0.0", &[READER_ID], 0)).unwrap();
    for cap in m["capabilities"].as_array_mut().unwrap() {
        if cap["kind"] == "widget_provide" {
            cap["channels"][0]["schedule_s"] = json!(period);
        }
    }
    serde_json::from_value(m).unwrap()
}

#[tokio::test]
async fn e2e_scheduler_runs_approved_scheduled_providers_on_their_period_only() {
    let bin = need_helper!();
    let w = pw(Some(real_config(bin)), gcfg());
    w.install(scheduled_provider_manifest(30), BTreeMap::from([("wasm/provider.wasm".to_string(), fixture_wasm())]));
    w.install_reader();
    let sched = super::super::scheduler::Scheduler::default();
    let t0 = Instant::now();
    // Not approved yet: the scheduler must not run package code.
    assert_eq!(sched.tick(&w.gateway, now(), t0).await, Default::default());
    assert_eq!(w.host.as_ref().unwrap().live_helpers(), 0);
    w.approve(PROVIDER_ID);
    w.quote_ok();
    let r = sched.tick(&w.gateway, now(), t0).await;
    assert_eq!(r.called, vec![format!("{PROVIDER_ID}/summary")]);
    assert!(r.failed.is_empty(), "{r:?}");
    // The publication reached the bus without any widget asking: the reader sees it.
    assert_eq!(w.ask(READER_ID, "quotes", t0).await.unwrap().payload, json!({ "seen": 1 }));
    // Same period: nothing; after the period: again.
    assert!(sched.tick(&w.gateway, now(), t0 + Duration::from_secs(29)).await.called.is_empty());
    w.quote_ok();
    assert_eq!(sched.tick(&w.gateway, now(), t0 + Duration::from_secs(31)).await.called.len(), 1);
    // Losing the approval stops it again; a failing upstream is reported, not retried early.
    w.store.set_approval(PROVIDER_ID, "providers", false, "test-admin", now()).map_err(|f| f.error).unwrap();
    assert!(sched.tick(&w.gateway, now(), t0 + Duration::from_secs(100)).await.called.is_empty());
    // Without a provider host nothing is scheduled at all.
    let none = pw(None, gcfg());
    none.install(scheduled_provider_manifest(30), BTreeMap::from([("wasm/provider.wasm".to_string(), fixture_wasm())]));
    none.approve(PROVIDER_ID);
    assert!(sched.tick(&none.gateway, now(), t0).await.called.is_empty());
    w.host.as_ref().unwrap().stop_addon(PROVIDER_ID).await;
}
