//! Widget runtime tests: asset serving, the data gateway, the fetcher's SSRF
//! protections and the hostile cases.  No test touches the network, the real
//! service, sudo or systemctl: DNS and the transport are in-memory mocks.

use super::assets::{permissions_policy, AddonLoader, StaticTrust, WIDGET_CSP};
use super::gateway::{Gateway, GatewayConfig};
use super::http::{
    channel_response_for_test, serve_asset, serve_data, serve_data_with_headers, serve_descriptor,
    serve_public_data_with_headers, Runtime,
};
use super::net::*;
use super::secrets::{FileSecrets, MemorySecrets, SecretStore};
use crate::addon_pkg::builder::build_signed_package;
use crate::addon_pkg::channels::Redirects;
use crate::addon_pkg::container::SignatureEnvelope;
use crate::addon_pkg::crypto::SigningKey;
use crate::addon_pkg::manifest::PackageManifest;
use crate::addon_pkg::store::{InstallOptions, PackageStore};
use crate::addon_pkg::testkit::*;
use crate::addon_pkg::trust::{sign_revocations, Revocations, Tier, TrustStore};
use axum::http::{header, HeaderMap, StatusCode};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---- mocks ------------------------------------------------------------------

/// Each lookup of a host pops the next scripted answer; the last answer repeats.
#[derive(Default)]
struct MockResolver {
    answers: Mutex<HashMap<String, VecDeque<Vec<IpAddr>>>>,
    lookups: Mutex<Vec<String>>,
}

impl MockResolver {
    fn script(&self, host: &str, answers: Vec<Vec<&str>>) {
        let parsed = answers.into_iter().map(|a| a.into_iter().map(|s| s.parse().unwrap()).collect()).collect();
        self.answers.lock().unwrap().insert(host.to_string(), parsed);
    }
    fn lookup_count(&self) -> usize {
        self.lookups.lock().unwrap().len()
    }
}

impl Resolver for MockResolver {
    fn resolve<'a>(&'a self, host: &'a str, _port: u16) -> BoxFut<'a, Result<Vec<IpAddr>, FetchError>> {
        Box::pin(async move {
            self.lookups.lock().unwrap().push(host.to_string());
            let mut map = self.answers.lock().unwrap();
            match map.get_mut(host) {
                Some(queue) if queue.len() > 1 => Ok(queue.pop_front().unwrap()),
                Some(queue) => Ok(queue.front().cloned().unwrap_or_default()),
                None => Err(FetchError::Dns),
            }
        })
    }
}

#[derive(Debug, Clone)]
struct Seen {
    url: String,
    ip: IpAddr,
    headers: Vec<(String, String)>,
    post_json: Option<String>,
}

#[derive(Default)]
struct MockTransport {
    script: Mutex<VecDeque<Result<RawResponse, FetchError>>>,
    seen: Mutex<Vec<Seen>>,
}

impl MockTransport {
    fn push(&self, response: Result<RawResponse, FetchError>) {
        self.script.lock().unwrap().push_back(response);
    }
    fn ok_json(&self, body: &str) {
        self.push(Ok(RawResponse { status: 200, location: None, content_type: Some("application/json; charset=utf-8".into()), body: body.as_bytes().to_vec() }));
    }
    fn redirect(&self, to: &str) {
        self.push(Ok(RawResponse { status: 302, location: Some(to.into()), content_type: None, body: vec![] }));
    }
    fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
    fn last(&self) -> Seen {
        self.seen.lock().unwrap().last().cloned().expect("a request was made")
    }
}

impl Transport for MockTransport {
    fn get<'a>(&'a self, request: &'a PinnedRequest<'a>) -> BoxFut<'a, Result<RawResponse, FetchError>> {
        Box::pin(async move {
            self.seen.lock().unwrap().push(Seen { url: request.url.to_string(), ip: request.ip, headers: request.headers.to_vec(), post_json: request.post_json.map(str::to_string) });
            self.script.lock().unwrap().pop_front().unwrap_or(Err(FetchError::Connect))
        })
    }
}

// ---- world ------------------------------------------------------------------

const ID: &str = "acme.widget";
const HOST: &str = "api.widget.example.com";

fn channels_json() -> serde_json::Value {
    serde_json::json!([
        {
            "kind": "network_egress",
            "channels": [
                { "name": "weather", "url": format!("https://{HOST}/v1/forecast?city={{city}}"),
                  "params": { "city": { "type": "string", "max_len": 40 } }, "cache_s": 30, "min_interval_s": 1 },
                { "name": "keyed", "url": format!("https://{HOST}/v1/keyed?q={{q}}"),
                  "params": { "q": { "type": "string" } },
                  "secret": { "slot": "api_key", "as": "query:key" }, "cache_s": 1 },
                { "name": "hdr", "url": format!("https://{HOST}/v1/hdr"),
                  "secret": { "slot": "token", "as": "header:X-Api-Key" }, "cache_s": 1 },
                { "name": "bearer", "url": format!("https://{HOST}/v1/bearer"),
                  "secret": { "slot": "token", "as": "bearer" }, "cache_s": 1 },
                { "name": "follow", "url": format!("https://{HOST}/v1/follow"), "redirects": "same_host", "cache_s": 1 },
                { "name": "text", "url": format!("https://{HOST}/v1/text"), "content_types": ["text/plain"], "cache_s": 1 }
            ]
        },
        {
            "kind": "host_api_read", "scope": "calendar",
            "channels": [ { "name": "calendar", "provider": "screentra.calendar", "channel": "events" } ]
        }
    ])
}

fn widget_files() -> BTreeMap<String, Vec<u8>> {
    BTreeMap::from([
        ("web/index.html".to_string(), b"<!doctype html><script src=\"app.js\"></script>".to_vec()),
        ("web/app.js".to_string(), b"window.top.location='http://evil'; fetch('http://evil'); new WebSocket('ws://evil');".to_vec()),
        ("web/style.css".to_string(), b"body{margin:0}".to_vec()),
        ("web/logo.svg".to_string(), b"<svg xmlns='http://www.w3.org/2000/svg'></svg>".to_vec()),
        ("data/blob.bin".to_string(), vec![1, 2, 3]),
    ])
}

fn widget_manifest(id: &str, version: &str, capabilities: serde_json::Value) -> PackageManifest {
    serde_json::from_value(serde_json::json!({
        "schema_version": 2, "id": id, "name": "Widget", "version": version,
        "components": [{ "type": "widget", "id": "main", "entry": "web/index.html" }],
        "capabilities": capabilities
    }))
    .unwrap()
}

struct World {
    store: TestStore,
    key: SigningKey,
    trust: Arc<TrustStore>,
    resolver: Arc<MockResolver>,
    transport: Arc<MockTransport>,
    secrets: Arc<MemorySecrets>,
    rt: Arc<Runtime>,
    digest: String,
    kill_dir: TempDir,
}

fn world_with(capabilities: serde_json::Value, config: GatewayConfig) -> World {
    let key = key();
    let trust = Arc::new(store_with(vec![trust_key(&key, Tier::Local, &["acme"])]));
    let store = TestStore::new("rt");
    let bytes = build_signed_package(widget_manifest(ID, "1.0.0", capabilities), &widget_files(), &key, signed_at()).unwrap();
    let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: "upload", seed: false };
    let outcome = store.install(&raw(&bytes), &trust, &opts).map_err(|f| f.error).unwrap();
    assert!(outcome.state.is_some());
    let (state, _) = store.set_enabled(ID, true, now()).map_err(|f| f.error).unwrap();
    assert!(state.is_active());
    let digest = state.current_record().unwrap().manifest_sha256.clone();
    let resolver = Arc::new(MockResolver::default());
    resolver.script(HOST, vec![vec!["93.184.216.34"]]);
    let transport = Arc::new(MockTransport::default());
    let secrets = Arc::new(MemorySecrets::default());
    let loader = Arc::new(AddonLoader::new(PackageStore::new(store.root().to_path_buf()), Arc::new(StaticTrust(trust.clone()))));
    let gateway = Gateway::new(
        loader,
        Fetcher::new(resolver.clone(), transport.clone()),
        secrets.clone(),
        config,
    );
    let kill_dir = temp_dir("rt-kill");
    let rt = Arc::new(Runtime::new(gateway, kill_dir.join("addons.disabled")));
    World { store, key, trust, resolver, transport, secrets, rt, digest, kill_dir }
}

fn world() -> World {
    world_with(channels_json(), GatewayConfig::default())
}

fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

async fn ask(w: &World, channel: &str, p: &[(&str, &str)], at: Instant) -> Result<super::gateway::ChannelResponse, super::RuntimeError> {
    w.rt.gateway.request(ID, channel, &params(p), now(), at).await
}

fn code(r: Result<super::gateway::ChannelResponse, super::RuntimeError>) -> (u16, &'static str) {
    let e = r.unwrap_err();
    (e.status, e.code)
}

fn asset(w: &World, path: &str) -> axum::response::Response {
    serve_asset(&w.rt, ID, &w.digest, path, &HeaderMap::new())
}

fn status_of(w: &World, path: &str) -> u16 {
    asset(w, path).status().as_u16()
}

// ---- asset serving ----------------------------------------------------------

#[test]
fn serves_verified_assets_with_strict_headers_and_cache_policy() {
    let w = world();
    let html = asset(&w, "web/index.html");
    assert_eq!(html.status(), StatusCode::OK);
    let h = html.headers();
    assert_eq!(h[header::CONTENT_SECURITY_POLICY], WIDGET_CSP);
    assert_eq!(h["permissions-policy"], permissions_policy().as_str());
    assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(h["referrer-policy"], "no-referrer");
    assert_eq!(h[header::CACHE_CONTROL], "no-cache", "the document is revalidated on every load");
    assert_eq!(h[header::CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(h["access-control-allow-origin"], "*");
    let js = asset(&w, "web/app.js");
    assert_eq!(js.headers()[header::CACHE_CONTROL], "public, max-age=31536000, immutable");
    assert_eq!(js.headers()[header::CONTENT_TYPE], "text/javascript; charset=utf-8");
    assert_eq!(js.headers()[header::CONTENT_SECURITY_POLICY], WIDGET_CSP);
    assert_eq!(asset(&w, "web/logo.svg").headers()[header::CONTENT_TYPE], "image/svg+xml");
    // Unknown extensions are served as opaque bytes.
    assert_eq!(asset(&w, "data/blob.bin").headers()[header::CONTENT_TYPE], "application/octet-stream");
    // Conditional request: 304, still with the policy headers, only because the add-on is active.
    let etag = js.headers()[header::ETAG].to_str().unwrap().to_string();
    let mut cond = HeaderMap::new();
    cond.insert(header::IF_NONE_MATCH, etag.parse().unwrap());
    let r = serve_asset(&w.rt, ID, &w.digest, "web/app.js", &cond);
    assert_eq!(r.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(r.headers()[header::CONTENT_SECURITY_POLICY], WIDGET_CSP);
}

#[test]
fn csp_and_permissions_policy_close_every_escape_hatch() {
    let directives: HashMap<&str, &str> = WIDGET_CSP
        .split(';')
        .map(|d| d.trim())
        .filter(|d| !d.is_empty())
        .map(|d| d.split_once(' ').unwrap_or((d, "")))
        .collect();
    let sandbox = directives["sandbox"];
    assert_eq!(sandbox, "allow-scripts", "opaque origin: no same-origin, top-navigation, popups, forms, modals, downloads");
    for closed in ["connect-src", "frame-src", "child-src", "worker-src", "object-src", "manifest-src", "media-src", "base-uri", "form-action", "default-src"] {
        assert_eq!(directives[closed], "'none'", "{closed} must be 'none'");
    }
    assert_eq!(directives["script-src"], "'self'", "no inline script, no eval, no remote script");
    assert_eq!(directives["img-src"], "'self' data:");
    assert!(!WIDGET_CSP.contains("unsafe-eval") && !WIDGET_CSP.contains("*") && !WIDGET_CSP.contains("http"));
    let policy = permissions_policy();
    for feature in ["camera", "microphone", "geolocation", "display-capture", "usb", "serial", "hid", "payment", "clipboard-read", "fullscreen"] {
        assert!(policy.contains(&format!("{feature}=()")), "{feature} must be denied");
    }
    // Names Chromium does not recognise were removed (they only produced "Unrecognized feature" console noise).
    for unknown in ["ambient-light-sensor", "battery", "bluetooth", "document-domain", "web-share"] {
        assert!(!policy.contains(unknown), "{unknown} is not a recognised Permissions-Policy feature");
    }
    assert_eq!(policy.split(", ").count(), 25, "every remaining feature is denied exactly once");
    assert!(policy.split(", ").all(|d| d.ends_with("=()")));
    assert!(!policy.contains("=(self)") && !policy.contains("*"));
}

#[test]
fn only_files_the_signed_manifest_lists_can_be_named() {
    let w = world();
    for path in [
        "../manifest.json", "web/../manifest.json", "web/../../acme.widget/state.json", "manifest.json", "manifest.sig",
        "/etc/passwd", "web//app.js", "web/./app.js", "web\\app.js", "web/app.js/", "", ".", "..", "web/%2e%2e/manifest.json",
        "WEB/APP.JS", "web/app.js\0", "web/missing.js", "versions/1.0.0/web/app.js",
    ] {
        assert_eq!(status_of(&w, path), 404, "{path:?} must not be served");
    }
    assert_eq!(status_of(&w, "web/app.js"), 200);
    // A different add-on id or a stale/forged digest never matches.
    assert_eq!(serve_asset(&w.rt, "acme.other", &w.digest, "web/app.js", &HeaderMap::new()).status(), 404);
    assert_eq!(serve_asset(&w.rt, ID, &"0".repeat(64), "web/app.js", &HeaderMap::new()).status(), 404);
    assert_eq!(serve_asset(&w.rt, ID, "current", "web/app.js", &HeaderMap::new()).status(), 404);
    assert_eq!(serve_asset(&w.rt, "../acme.widget", &w.digest, "web/app.js", &HeaderMap::new()).status(), 404);
    assert_eq!(serve_asset(&w.rt, "", &w.digest, "web/app.js", &HeaderMap::new()).status(), 404);
}

#[tokio::test]
async fn traversal_attempts_through_the_real_router_are_refused() {
    use tower::ServiceExt;
    let w = world();
    let rt = w.rt.clone();
    let app = axum::Router::new().route(
        "/addon-assets/{id}/{digest}/{*path}",
        axum::routing::get(move |axum::extract::Path((id, digest, path)): axum::extract::Path<(String, String, String)>, headers: HeaderMap| {
            let rt = rt.clone();
            async move { serve_asset(&rt, &id, &digest, &path, &headers) }
        }),
    );
    let get = |uri: String| {
        let app = app.clone();
        async move {
            app.oneshot(axum::http::Request::builder().uri(uri).body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    let base = format!("/addon-assets/{ID}/{}", w.digest);
    assert_eq!(get(format!("{base}/web/app.js")).await, 200);
    for evil in ["web/%2e%2e/manifest.json", "%2e%2e/manifest.json", "web%2f..%2fmanifest.json", "web/..%2fmanifest.json", "%2fetc%2fpasswd", "web/app.js%00", "web/app.js%5c..%5cmanifest.json"] {
        let status = get(format!("{base}/{evil}")).await;
        assert!(status == 404 || status == 400, "{evil} gave {status}");
    }
}

#[test]
fn disabled_removed_and_updated_add_ons_stop_being_served() {
    let w = world();
    assert_eq!(status_of(&w, "web/app.js"), 200);
    w.store.set_enabled(ID, false, now()).map_err(|f| f.error).unwrap();
    assert_eq!(status_of(&w, "web/app.js"), 410, "admin disable unloads immediately");
    assert_eq!(serve_descriptor(&w.rt, ID).status(), 410);
    w.store.set_enabled(ID, true, now()).map_err(|f| f.error).unwrap();
    assert_eq!(status_of(&w, "web/app.js"), 200);
    // An update changes the manifest digest: the old URL stops working.
    let bytes = build_signed_package(widget_manifest(ID, "1.1.0", channels_json()), &widget_files(), &w.key, signed_at()).unwrap();
    let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: "upload", seed: false };
    w.store.install(&raw(&bytes), &w.trust, &opts).map_err(|f| f.error).unwrap();
    assert_eq!(status_of(&w, "web/app.js"), 410, "update without re-approval has no grant: not active");
    w.store.set_enabled(ID, true, now()).map_err(|f| f.error).unwrap();
    assert_eq!(status_of(&w, "web/app.js"), 404, "stale digest in the URL after an update");
    w.store.remove(ID).map_err(|f| f.error).unwrap();
    assert_eq!(status_of(&w, "web/app.js"), 404);
}

fn revoked(mutate: impl FnOnce(&World, &mut Revocations)) -> World {
    let w = world();
    // Rebuild the runtime over a trust store carrying a (test-only, directly applied) revocation state.
    let mut trust = (*w.trust).clone();
    mutate(&w, &mut trust.revocations);
    let loader = Arc::new(AddonLoader::new(PackageStore::new(w.store.root().to_path_buf()), Arc::new(StaticTrust(Arc::new(trust)))));
    let gateway = Gateway::new(loader, Fetcher::new(w.resolver.clone(), w.transport.clone()), w.secrets.clone(), GatewayConfig::default());
    World { rt: Arc::new(Runtime::new(gateway, w.kill_dir.join("addons.disabled"))), ..w }
}

#[test]
fn revoked_keys_versions_packages_and_floors_are_refused_even_while_enabled() {
    let w = revoked(|w, r| {
        r.revoked_key_ids.insert(w.key.key_id());
    });
    assert_eq!(status_of(&w, "web/app.js"), 410, "revoked key");
    let w = revoked(|_, r| {
        r.revoked_versions.insert((ID.to_string(), "1.0.0".to_string()));
    });
    assert_eq!(status_of(&w, "web/app.js"), 410, "revoked version");
    let w = revoked(|_, r| {
        r.min_versions.insert(ID.to_string(), "1.0.1".to_string());
    });
    assert_eq!(status_of(&w, "web/app.js"), 410, "below the hard floor");
    let w = revoked(|w, r| {
        let sha = w.store.state(ID).unwrap().unwrap().current_record().unwrap().package_sha256.clone();
        r.revoked_package_sha256.insert(sha);
    });
    assert_eq!(status_of(&w, "web/app.js"), 410, "revoked package digest");
    assert_eq!(serve_descriptor(&w.rt, ID).status(), 410);
    let r = futures_block(serve_data(&w.rt, ID, "weather", Some("city=x")));
    assert_eq!(r.status(), 410);
    assert_eq!(w.transport.calls(), 0);
}

#[test]
fn a_revocation_list_signed_by_a_trusted_root_applies_to_a_running_widget() {
    let root = key();
    let signer = key();
    let mut root_entry = trust_key(&root, Tier::FirstParty, &["root"]);
    root_entry.can_sign_revocations = true;
    let mut trust = store_with(vec![trust_key(&signer, Tier::Local, &["acme"]), root_entry]);
    let store = TestStore::new("rt-rev");
    let bytes = build_signed_package(widget_manifest(ID, "1.0.0", channels_json()), &widget_files(), &signer, signed_at()).unwrap();
    let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: "upload", seed: false };
    store.install(&raw(&bytes), &trust, &opts).map_err(|f| f.error).unwrap();
    let (state, _) = store.set_enabled(ID, true, now()).map_err(|f| f.error).unwrap();
    let digest = state.current_record().unwrap().manifest_sha256.clone();
    let make = |trust: &TrustStore| {
        let loader = Arc::new(AddonLoader::new(PackageStore::new(store.root().to_path_buf()), Arc::new(StaticTrust(Arc::new(trust.clone())))));
        let gateway = Gateway::new(loader, Fetcher::new(Arc::new(MockResolver::default()), Arc::new(MockTransport::default())), Arc::new(MemorySecrets::default()), GatewayConfig::default());
        Runtime::new(gateway, store.root().join("no-kill-file"))
    };
    assert_eq!(serve_asset(&make(&trust), ID, &digest, "web/app.js", &HeaderMap::new()).status(), 200);
    let doc = crate::addon_pkg::trust::RevocationDoc {
        format: crate::addon_pkg::trust::REVOCATIONS_FORMAT.into(), serial: 1, issued_at: signed_at().into(),
        revoked_key_ids: vec![signer.key_id()], revoked_versions: vec![], revoked_package_sha256: vec![], min_versions: BTreeMap::new(),
    };
    let (d, s) = sign_revocations(&doc, &root, signed_at()).unwrap();
    trust.apply_revocations(&d, &s, now()).unwrap();
    assert_eq!(serve_asset(&make(&trust), ID, &digest, "web/app.js", &HeaderMap::new()).status(), 410);
}

#[test]
fn tampered_files_manifests_and_links_are_never_served() {
    let w = world();
    let dir = w.store.root().join(ID).join("versions").join("1.0.0");
    // A file changed on disk no longer matches its signed digest.
    std::fs::write(dir.join("web/app.js"), b"alert(1)").unwrap();
    assert_eq!(status_of(&w, "web/app.js"), 500);
    assert_eq!(status_of(&w, "web/style.css"), 200, "other files are unaffected");
    // A symlink in place of a file is refused.
    #[cfg(unix)]
    {
        std::fs::remove_file(dir.join("web/style.css")).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", dir.join("web/style.css")).unwrap();
        assert_eq!(status_of(&w, "web/style.css"), 500);
    }
    // A changed manifest no longer matches the recorded digest (and its signature).
    let manifest = std::fs::read_to_string(dir.join("manifest.json")).unwrap();
    std::fs::write(dir.join("manifest.json"), manifest.replace("\"Widget\"", "\"Evil\"")).unwrap();
    assert_eq!(status_of(&w, "web/logo.svg"), 500);
    assert_eq!(serve_descriptor(&w.rt, ID).status(), 500);
}

#[test]
fn a_forged_signature_or_missing_grant_is_not_active() {
    let w = world();
    let dir = w.store.root().join(ID).join("versions").join("1.0.0");
    let sig_path = dir.join("manifest.sig");
    let original = std::fs::read(&sig_path).unwrap();
    // Signature by another key claiming the trusted key id.
    let stranger = key();
    let manifest = std::fs::read(dir.join("manifest.json")).unwrap();
    let envelope: SignatureEnvelope = serde_json::from_slice(&original).unwrap();
    let forged = SignatureEnvelope { sig: crate::addon_pkg::crypto::b64_encode(&stranger.sign(&manifest)), ..envelope };
    std::fs::write(&sig_path, serde_json::to_vec(&forged).unwrap()).unwrap();
    assert_eq!(status_of(&w, "web/app.js"), 410);
    std::fs::write(&sig_path, &original).unwrap();
    assert_eq!(status_of(&w, "web/app.js"), 200);
    // A grant that names a different package digest does not cover the installed package.
    let state_path = w.store.root().join(ID).join("state.json");
    let state = std::fs::read_to_string(&state_path).unwrap();
    let sha = w.store.state(ID).unwrap().unwrap().current_record().unwrap().package_sha256.clone();
    let grant_sha = format!("\"package_sha256\": \"{sha}\"");
    let replaced = state.replacen(&grant_sha, &format!("\"package_sha256\": \"{}\"", "0".repeat(64)), 1);
    assert_ne!(state, replaced);
    // The first occurrence is the version record's own digest; swap the grant's (second) instead.
    let second = state.rfind(&grant_sha).unwrap();
    let mut tampered = state.clone();
    tampered.replace_range(second..second + grant_sha.len(), &format!("\"package_sha256\": \"{}\"", "0".repeat(64)));
    std::fs::write(&state_path, tampered).unwrap();
    assert_eq!(status_of(&w, "web/app.js"), 403);
}

#[test]
fn global_kill_file_switches_every_route_off() {
    let w = world();
    assert_eq!(status_of(&w, "web/app.js"), 200);
    std::fs::write(w.kill_dir.join("addons.disabled"), b"").unwrap();
    assert_eq!(status_of(&w, "web/app.js"), 503);
    assert_eq!(serve_descriptor(&w.rt, ID).status(), 503);
    let r = futures_block(serve_data(&w.rt, ID, "weather", Some("city=x")));
    assert_eq!(r.status(), 503);
    assert_eq!(w.transport.calls(), 0);
}

fn futures_block<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
}

#[test]
fn descriptor_lists_components_and_channel_names_but_no_hosts_or_secret_slots() {
    let w = world();
    let r = serve_descriptor(&w.rt, ID);
    assert_eq!(r.status(), StatusCode::OK);
    let body = futures_block(axum::body::to_bytes(r.into_body(), 1 << 20)).unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["host_api"], "1");
    assert_eq!(json["digest"], w.digest.as_str());
    assert_eq!(json["components"][0]["frame_url"], format!("/addon-assets/{ID}/{}/web/index.html", w.digest).as_str());
    let names: Vec<_> = json["channels"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"weather") && names.contains(&"calendar"));
    for leak in [HOST, "api_key", "https://", "token", "secret"] {
        assert!(!text.contains(leak), "descriptor must not contain {leak:?}");
    }
    assert_eq!(json["limits"]["max_message_bytes"], 16384);
    assert_eq!(json["player_cache"], "cacheable");
    let weather = json["channels"].as_array().unwrap().iter().find(|c| c["name"] == "weather").unwrap();
    assert_eq!(weather["player_cache"], "cacheable");
    let calendar = json["channels"].as_array().unwrap().iter().find(|c| c["name"] == "calendar").unwrap();
    assert_eq!(calendar["player_cache"], "live-only", "internal channels have no cache_s");
}

#[test]
fn descriptor_player_cache_channel_override_beats_addon_default() {
    let caps = serde_json::json!([
        {
            "kind": "network_egress",
            "channels": [
                { "name": "weather", "url": format!("https://{HOST}/v1/forecast?city={{city}}"),
                  "params": { "city": { "type": "string", "max_len": 40 } }, "cache_s": 30, "min_interval_s": 1,
                  "player_cache": "live-only" }
            ]
        }
    ]);
    let w = world_with(caps, GatewayConfig::default());
    let r = serve_descriptor(&w.rt, ID);
    assert_eq!(r.status(), StatusCode::OK);
    let body = futures_block(axum::body::to_bytes(r.into_body(), 1 << 20)).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["player_cache"], "cacheable", "add-on default still follows cache_s");
    assert_eq!(json["channels"][0]["player_cache"], "live-only");
}

#[test]
fn descriptor_player_cache_addon_override_applies_when_channel_omits_it() {
    let key = key();
    let trust = Arc::new(store_with(vec![trust_key(&key, Tier::Local, &["acme"])]));
    let store = TestStore::new("rt-pcache");
    let mut manifest = widget_manifest(ID, "1.0.0", channels_json());
    manifest.player_cache = Some(crate::addon_pkg::manifest::PlayerCachePolicy::LiveOnly);
    let bytes = build_signed_package(manifest, &widget_files(), &key, signed_at()).unwrap();
    let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: "upload", seed: false };
    store.install(&raw(&bytes), &trust, &opts).map_err(|f| f.error).unwrap();
    store.set_enabled(ID, true, now()).map_err(|f| f.error).unwrap();
    let loader = AddonLoader::new(PackageStore::new(store.root().to_path_buf()), Arc::new(StaticTrust(trust)));
    let addon = loader.load_active(ID, now()).unwrap();
    let d = addon.descriptor();
    assert_eq!(d["player_cache"], "live-only");
    assert!(d["channels"].as_array().unwrap().iter().all(|c| c["player_cache"] == "live-only"));
}

#[test]
fn flag_parsing_defaults_to_off() {
    for off in [None, Some(""), Some("0"), Some("false"), Some("off"), Some("no"), Some("2"), Some("enabled?")] {
        assert!(!super::flag_enabled(off), "{off:?}");
    }
    for on in [Some("1"), Some("true"), Some(" TRUE "), Some("on"), Some("yes")] {
        assert!(super::flag_enabled(on), "{on:?}");
    }
}

#[test]
fn default_on_flags_only_turn_off_when_told_to() {
    for off in [Some("0"), Some("false"), Some(" OFF "), Some("no")] {
        assert!(!super::flag_default_on(off), "{off:?}");
    }
    for on in [None, Some(""), Some("1"), Some("true"), Some("yes"), Some("whatever")] {
        assert!(super::flag_default_on(on), "{on:?}");
    }
}

// ---- IP policy and the fetcher ----------------------------------------------

#[test]
fn ip_policy_rejects_every_non_public_range_and_embedded_private_addresses() {
    for ip in [
        "127.0.0.1", "127.255.255.254", "10.0.0.1", "172.16.0.1", "172.31.255.255", "192.168.1.1", "169.254.169.254", "169.254.0.1",
        "0.0.0.0", "0.1.2.3", "100.64.0.1", "100.127.255.255", "192.0.0.1", "192.0.2.1", "198.51.100.1", "203.0.113.1", "198.18.0.1",
        "224.0.0.1", "239.255.255.255", "240.0.0.1", "255.255.255.255", "192.88.99.1",
        "::1", "::", "fe80::1", "fc00::1", "fd12:3456::1", "ff02::1", "::ffff:10.0.0.1", "::ffff:127.0.0.1", "::ffff:192.168.0.1",
        "64:ff9b::a00:1", "64:ff9b::7f00:1", "64:ff9b::a9fe:a9fe", "64:ff9b:1::1", "2002:a00:1::1", "2002:7f00:1::", "2002:c0a8:101::1",
        "2001::1", "2001:db8::1", "fec0::1", "100::1", "5f00::1",
    ] {
        assert!(ip_disallowed(ip.parse().unwrap()), "{ip} must be rejected");
    }
    for ip in ["93.184.216.34", "8.8.8.8", "1.1.1.1", "151.101.1.69", "2606:2800:220:1:248:1893:25c8:1946", "2a00:1450:4001:81b::200e", "64:ff9b::808:808", "2002:808:808::1"] {
        assert!(!ip_disallowed(ip.parse().unwrap()), "{ip} is public");
    }
}

fn plan(url: &str, redirects: Redirects) -> FetchPlan {
    FetchPlan {
        url: url.to_string(), host: HOST.to_string(), port: 443, headers: vec![], max_bytes: 4096,
        content_types: vec!["application/json".to_string()], redirects, timeout: Duration::from_secs(5), post_json: None,
    }
}

fn fetcher() -> (Fetcher, Arc<MockResolver>, Arc<MockTransport>) {
    let resolver = Arc::new(MockResolver::default());
    resolver.script(HOST, vec![vec!["93.184.216.34"]]);
    let transport = Arc::new(MockTransport::default());
    (Fetcher::new(resolver.clone(), transport.clone()), resolver, transport)
}

#[tokio::test]
async fn provider_fetch_batches_post_fixed_bodies_and_deliver_raw_bytes_in_order() {
    use base64::Engine as _;
    let caps = serde_json::json!([{ "kind": "network_egress", "channels": [
        { "name": "post", "url": format!("https://{HOST}/v1/search"), "method": "POST",
          "body": { "draw": 1, "length": 1000 }, "deliver": "raw", "content_types": ["*/*"], "cache_s": 1, "min_interval_s": 0 },
        { "name": "weather", "url": format!("https://{HOST}/v1/forecast?city={{city}}"),
          "params": { "city": { "type": "string", "max_len": 40 } }, "cache_s": 1, "min_interval_s": 0 }
    ] }]);
    let w = world_with(caps, GatewayConfig::default());
    w.transport.ok_json(r#"{"v":1}"#);
    w.transport.ok_json(r#"{"v":1}"#);
    let req = serde_json::json!({ "batch": [
        { "channel": "post" },
        { "channel": "weather", "params": { "city": "Erie" } },
        { "channel": "nope" },
        { "batch": [] },
        "not an object"
    ] });
    let answer = w.rt.gateway.provider_host_op_for_test(ID, "fetch", &req, now(), Instant::now()).await;
    assert_eq!(answer["ok"], true);
    let results = answer["results"].as_array().unwrap();
    assert_eq!(results.len(), 5);
    assert_eq!(results[0]["ok"], true);
    let b64 = results[0]["payload"]["base64"].as_str().unwrap();
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(b64).unwrap(), br#"{"v":1}"#);
    assert_eq!(results[0]["payload"]["content_type"], "application/json", "media type essence");
    assert_eq!(results[1]["payload"], serde_json::json!({ "v": 1 }));
    assert_eq!(results[2]["error"], "unknown_channel");
    assert_eq!(results[3]["error"], "bad_request", "nested batches are refused");
    assert_eq!(results[4]["error"], "bad_request");
    let seen = w.transport.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    let post = seen.iter().find(|s| s.url.contains("/v1/search")).unwrap();
    assert_eq!(post.post_json.as_deref(), Some(r#"{"draw":1,"length":1000}"#));
    let get = seen.iter().find(|s| s.url.contains("/v1/forecast")).unwrap();
    assert!(get.post_json.is_none());
    // Empty and oversized batches are refused outright.
    let empty = w.rt.gateway.provider_host_op_for_test(ID, "fetch", &serde_json::json!({ "batch": [] }), now(), Instant::now()).await;
    assert_eq!(empty["error"], "bad_request");
    let big: Vec<_> = (0..65).map(|_| serde_json::json!({ "channel": "weather" })).collect();
    let big = w.rt.gateway.provider_host_op_for_test(ID, "fetch", &serde_json::json!({ "batch": big }), now(), Instant::now()).await;
    assert_eq!(big["error"], "bad_request");
    // A raw channel is never reachable from a widget.
    assert_eq!(code(ask(&w, "post", &[], Instant::now()).await), (404, "unknown_channel"));
}

#[tokio::test]
async fn fetcher_refuses_urls_that_leave_the_declared_destination() {
    let (f, resolver, transport) = fetcher();
    for url in [
        "http://api.widget.example.com/x", "https://other.example.com/x", "https://api.widget.example.com:8443/x",
        "https://user@api.widget.example.com/x", "https://user:pw@api.widget.example.com/x", "https://api.widget.example.com/x#f",
        "https://127.0.0.1/x", "https://2130706433/x", "https://0x7f.0.0.1/x", "https://[::1]/x", "https://169.254.169.254/latest/meta-data",
        "https://api.widget.example.com.evil.com/x", "https://evil.com/?https://api.widget.example.com/", "ftp://api.widget.example.com/",
        "file:///etc/passwd", "javascript:alert(1)", "https://api.widget.example.com/x\n", "not a url",
    ] {
        let r = f.fetch(&plan(url, Redirects::None)).await;
        assert!(matches!(r, Err(FetchError::Blocked(_))), "{url} -> {r:?}");
    }
    assert_eq!(transport.calls(), 0);
    assert_eq!(resolver.lookup_count(), 0, "nothing was even resolved");
}

#[tokio::test]
async fn any_private_address_in_a_lookup_rejects_it_and_nothing_is_sent() {
    for answer in [
        vec!["127.0.0.1"], vec!["10.1.2.3"], vec!["169.254.169.254"], vec!["::1"], vec!["fe80::1"], vec!["93.184.216.34", "10.0.0.5"],
        vec!["10.0.0.5", "93.184.216.34"], vec!["::ffff:192.168.1.1"], vec!["64:ff9b::a00:1"],
    ] {
        let (f, resolver, transport) = fetcher();
        resolver.script(HOST, vec![answer.clone()]);
        let r = f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::None)).await;
        assert_eq!(r.unwrap_err(), FetchError::Blocked("address"), "{answer:?}");
        assert_eq!(transport.calls(), 0);
    }
    // Empty answer and DNS failure.
    let (f, resolver, _) = fetcher();
    resolver.script(HOST, vec![vec![]]);
    assert_eq!(f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::None)).await.unwrap_err(), FetchError::Dns);
}

#[tokio::test]
async fn the_connection_is_pinned_to_the_validated_address_so_dns_rebinding_cannot_win() {
    let (f, resolver, transport) = fetcher();
    // First lookup: public.  Any later lookup: loopback (the rebinding answer).
    resolver.script(HOST, vec![vec!["93.184.216.34"], vec!["127.0.0.1"]]);
    transport.ok_json("{\"ok\":true}");
    let r = f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::None)).await.unwrap();
    assert_eq!(r.body, b"{\"ok\":true}");
    assert_eq!(resolver.lookup_count(), 1, "resolved exactly once per hop");
    assert_eq!(transport.last().ip, "93.184.216.34".parse::<IpAddr>().unwrap(), "connect uses the validated address, not a fresh lookup");
    // A rebind between hops is caught because every hop is re-resolved and re-validated.
    let (f, resolver, transport) = fetcher();
    resolver.script(HOST, vec![vec!["93.184.216.34"], vec!["127.0.0.1"]]);
    transport.redirect(&format!("https://{HOST}/second"));
    transport.ok_json("{}");
    let r = f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::SameHost)).await;
    assert_eq!(r.unwrap_err(), FetchError::Blocked("address"));
    assert_eq!(transport.calls(), 1, "the rebound hop was never sent");
}

#[tokio::test]
async fn redirects_are_denied_or_confined_to_the_same_host_and_revalidated() {
    // Policy none.
    let (f, _, transport) = fetcher();
    transport.redirect(&format!("https://{HOST}/elsewhere"));
    assert_eq!(f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::None)).await.unwrap_err().code(), "redirect_denied");
    assert_eq!(transport.calls(), 1);
    // Same-host redirect is followed (and relative locations resolve against the current URL).
    let (f, resolver, transport) = fetcher();
    transport.redirect("/moved");
    transport.ok_json("{\"a\":1}");
    let r = f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::SameHost)).await.unwrap();
    assert_eq!(r.body, b"{\"a\":1}");
    assert_eq!(transport.last().url, format!("https://{HOST}/moved"));
    assert_eq!(resolver.lookup_count(), 2);
    // Hostile locations.
    for location in [
        "https://127.0.0.1/", "https://10.0.0.1/admin", "https://169.254.169.254/latest/meta-data", "https://[::1]/", "https://evil.example.com/",
        "http://api.widget.example.com/downgrade", "https://api.widget.example.com:8443/", "https://user@api.widget.example.com/",
        "//evil.example.com/x", "file:///etc/passwd", "javascript:alert(1)", "https://localhost/", "gopher://api.widget.example.com/",
    ] {
        let (f, _, transport) = fetcher();
        transport.redirect(location);
        transport.ok_json("{}");
        let r = f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::SameHost)).await;
        assert!(r.is_err(), "{location} must not be followed: {r:?}");
        assert_eq!(transport.calls(), 1, "{location}: only the first hop was sent");
    }
    // Too many hops, and a redirect without a location.
    let (f, _, transport) = fetcher();
    for _ in 0..5 {
        transport.redirect("/again");
    }
    assert_eq!(f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::SameHost)).await.unwrap_err(), FetchError::Redirect("too many redirects"));
    assert_eq!(transport.calls(), MAX_REDIRECTS + 1);
    let (f, _, transport) = fetcher();
    transport.push(Ok(RawResponse { status: 301, ..Default::default() }));
    assert!(f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::SameHost)).await.is_err());
}

#[tokio::test]
async fn secrets_ride_only_the_first_hop_and_response_limits_are_enforced() {
    let (f, _, transport) = fetcher();
    let mut p = plan(&format!("https://{HOST}/x?key=SECRET1234"), Redirects::SameHost);
    p.headers = vec![("X-Api-Key".into(), "SECRET1234".into())];
    transport.redirect("/second");
    transport.ok_json("{}");
    f.fetch(&p).await.unwrap();
    let seen = transport.seen.lock().unwrap().clone();
    assert_eq!(seen[0].headers.len(), 1);
    assert!(seen[1].headers.is_empty() && !seen[1].url.contains("SECRET"), "no credentials on the redirected hop");
    // Status, content type, size.
    let (f, _, transport) = fetcher();
    transport.push(Ok(RawResponse { status: 500, content_type: Some("application/json".into()), body: b"{}".to_vec(), ..Default::default() }));
    assert_eq!(f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::None)).await.unwrap_err(), FetchError::Status(500));
    transport.push(Ok(RawResponse { status: 200, content_type: Some("text/html".into()), body: b"<html>".to_vec(), ..Default::default() }));
    assert_eq!(f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::None)).await.unwrap_err(), FetchError::ContentType);
    transport.push(Ok(RawResponse { status: 200, content_type: None, body: b"{}".to_vec(), ..Default::default() }));
    assert_eq!(f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::None)).await.unwrap_err(), FetchError::ContentType);
    transport.push(Ok(RawResponse { status: 200, content_type: Some("application/json".into()), body: vec![b' '; 5000], ..Default::default() }));
    assert_eq!(f.fetch(&plan(&format!("https://{HOST}/x"), Redirects::None)).await.unwrap_err(), FetchError::TooLarge);
}

// ---- gateway ----------------------------------------------------------------

#[tokio::test]
async fn gateway_fetches_a_declared_channel_through_the_pinned_fetcher_and_caches_it() {
    let w = world();
    w.transport.ok_json("{\"temp\":61}");
    let t0 = Instant::now();
    let r = ask(&w, "weather", &[("city", "Pittsburgh PA")], t0).await.unwrap();
    assert_eq!(r.payload, serde_json::json!({ "temp": 61 }));
    assert!(!r.stale);
    let seen = w.transport.last();
    assert_eq!(seen.url, format!("https://{HOST}/v1/forecast?city=Pittsburgh%20PA"));
    assert_eq!(seen.ip, "93.184.216.34".parse::<IpAddr>().unwrap());
    // Fresh cache hit: no second upstream call.
    let again = ask(&w, "weather", &[("city", "Pittsburgh PA")], t0 + Duration::from_secs(5)).await.unwrap();
    assert_eq!(again.payload, r.payload);
    assert_eq!(w.transport.calls(), 1);
    // Different params are a different cache entry.
    w.transport.ok_json("{\"temp\":50}");
    let other = ask(&w, "weather", &[("city", "Erie")], t0 + Duration::from_secs(6)).await.unwrap();
    assert_eq!(other.payload, serde_json::json!({ "temp": 50 }));
    assert_eq!(w.transport.calls(), 2);
}

#[tokio::test]
async fn upstream_failure_serves_the_last_good_payload_marked_stale() {
    let w = world();
    let t0 = Instant::now();
    w.transport.ok_json("{\"temp\":61}");
    ask(&w, "weather", &[("city", "x")], t0).await.unwrap();
    // After the cache expires the upstream fails: stale payload, not an error.
    w.transport.push(Err(FetchError::Connect));
    let r = ask(&w, "weather", &[("city", "x")], t0 + Duration::from_secs(40)).await.unwrap();
    assert!(r.stale);
    assert_eq!(r.payload, serde_json::json!({ "temp": 61 }));
    // No cached payload => a clean error class with no internals.
    w.transport.push(Err(FetchError::Connect));
    let e = ask(&w, "weather", &[("city", "never-fetched")], t0 + Duration::from_secs(50)).await.unwrap_err();
    assert_eq!((e.status, e.code), (502, "upstream_unavailable"));
    assert!(!e.message.contains(HOST) && !e.message.contains("93.184"));
}

#[tokio::test]
async fn channels_must_be_declared_and_their_capability_granted() {
    let w = world();
    for name in ["nope", "WEATHER", "weather ", "../weather", "", "weather\n"] {
        assert_eq!(code(ask(&w, name, &[("city", "x")], Instant::now()).await), (404, "unknown_channel"), "{name:?}");
    }
    assert_eq!(w.transport.calls(), 0);
    // Unknown add-on / bad id.
    let e = w.rt.gateway.request("acme.missing", "weather", &params(&[]), now(), Instant::now()).await.unwrap_err();
    assert_eq!(e.status, 404);
    let e = w.rt.gateway.request("../x", "weather", &params(&[]), now(), Instant::now()).await.unwrap_err();
    assert_eq!(e.status, 404);
    // Remove the network_egress capability from the grant: the channel is declared but not allowed.
    let state_path = w.store.root().join(ID).join("state.json");
    let state = std::fs::read_to_string(&state_path).unwrap();
    std::fs::write(&state_path, state.replace("\"network_egress\"", "\"config_read\"")).unwrap();
    assert_eq!(code(ask(&w, "weather", &[("city", "x")], Instant::now()).await), (403, "not_granted"));
    assert_eq!(w.transport.calls(), 0);
}

#[tokio::test]
async fn parameters_are_validated_before_anything_is_fetched() {
    let w = world();
    let t = Instant::now();
    for bad in [
        vec![], vec![("city", "")], vec![("city", "..")], vec![("city", &*"x".repeat(41))], vec![("city", "a\nb")],
        vec![("city", "x"), ("extra", "1")], vec![("url", "https://evil.example.com/")], vec![("city", "x"), ("city2", "y")],
    ] {
        let r = ask(&w, "weather", &bad, t).await;
        assert_eq!(code(r), (400, "bad_params"), "{bad:?}");
    }
    assert_eq!(w.transport.calls(), 0);
    // Metacharacters are encoded, not interpreted: they cannot add query pairs, path segments or a host.
    w.transport.ok_json("{}");
    ask(&w, "weather", &[("city", "a&admin=1/../../x?y#z@evil.com")], t).await.unwrap();
    let url = w.transport.last().url;
    assert_eq!(url, format!("https://{HOST}/v1/forecast?city=a%26admin%3D1%2F..%2F..%2Fx%3Fy%23z%40evil.com"));
}

#[tokio::test]
async fn gateway_blocks_ssrf_targets_and_rebinding_through_the_whole_stack() {
    let t = Instant::now();
    for (i, answer) in [vec!["127.0.0.1"], vec!["10.0.0.7"], vec!["169.254.169.254"], vec!["::1"], vec!["93.184.216.34", "192.168.0.9"]].into_iter().enumerate() {
        let w = world();
        w.resolver.script(HOST, vec![answer]);
        let e = ask(&w, "weather", &[("city", "x")], t + Duration::from_secs(i as u64)).await.unwrap_err();
        assert_eq!((e.status, e.code), (502, "blocked"));
        assert_eq!(w.transport.calls(), 0);
    }
    // Rebinding: public at validation, loopback afterwards; the pinned connect never sees loopback.
    let w = world();
    w.resolver.script(HOST, vec![vec!["93.184.216.34"], vec!["127.0.0.1"]]);
    w.transport.ok_json("{\"ok\":1}");
    ask(&w, "weather", &[("city", "x")], t).await.unwrap();
    assert!(w.transport.seen.lock().unwrap().iter().all(|s| !s.ip.is_loopback()));
    // A redirect to a private address on a same_host channel is not followed.
    let w = world();
    w.transport.redirect("https://127.0.0.1/admin");
    let e = ask(&w, "follow", &[], t).await.unwrap_err();
    assert_eq!((e.status, e.code), (502, "blocked"));
    assert_eq!(w.transport.calls(), 1);
    // A redirect on a channel that did not opt in is refused.
    let w = world();
    w.transport.redirect(&format!("https://{HOST}/x"));
    assert_eq!(code(ask(&w, "weather", &[("city", "x")], t).await), (502, "redirect_denied"));
}

#[tokio::test]
async fn secrets_are_injected_host_side_and_never_reach_the_widget() {
    let w = world();
    let t = Instant::now();
    // Missing secret: clean error, no request.
    assert_eq!(code(ask(&w, "keyed", &[("q", "x")], t).await), (503, "secret_missing"));
    assert_eq!(w.transport.calls(), 0);
    w.secrets.set(ID, "api_key", "k3y/with space&=");
    w.secrets.set(ID, "token", "tok-123456");
    w.transport.ok_json("{\"echo\":\"k3y/with space&=\",\"nested\":[\"x tok-123456 y\"]}");
    let r = ask(&w, "keyed", &[("q", "term")], t + Duration::from_secs(30)).await.unwrap();
    let url = w.transport.last().url;
    assert_eq!(url, format!("https://{HOST}/v1/keyed?q=term&key=k3y%2Fwith%20space%26%3D"));
    // An upstream that echoes the secret cannot hand it to the widget.
    let rendered = serde_json::to_string(&r.payload).unwrap();
    assert!(!rendered.contains("k3y/with space&="), "{rendered}");
    assert!(rendered.contains("[redacted]"));
    // Header and bearer placement.
    w.transport.ok_json("{}");
    ask(&w, "hdr", &[], t + Duration::from_secs(5)).await.unwrap();
    assert!(w.transport.last().headers.iter().any(|(n, v)| n == "X-Api-Key" && v == "tok-123456"));
    w.transport.ok_json("{}");
    ask(&w, "bearer", &[], t + Duration::from_secs(5)).await.unwrap();
    assert!(w.transport.last().headers.iter().any(|(n, v)| n == "Authorization" && v == "Bearer tok-123456"));
    // Another add-on's slot can never be named (namespace is bound to the add-on id).
    assert!(w.secrets.get("acme.other", "api_key").is_none());
    // A secret holding control characters is refused rather than injected into a header.
    w.secrets.set(ID, "token", "bad\r\nX-Evil: 1");
    w.transport.ok_json("{}");
    assert_eq!(code(ask(&w, "hdr", &[], t + Duration::from_secs(10)).await), (503, "secret_missing"));
}

#[tokio::test]
async fn oversized_wrong_type_and_non_utf8_responses_are_rejected() {
    let w = world();
    let t = Instant::now();
    w.transport.push(Err(FetchError::TooLarge));
    assert_eq!(code(ask(&w, "weather", &[("city", "a")], t + Duration::from_secs(10)).await), (502, "too_large"));
    w.transport.push(Ok(RawResponse { status: 200, content_type: Some("text/html".into()), body: b"<script>".to_vec(), ..Default::default() }));
    assert_eq!(code(ask(&w, "weather", &[("city", "b")], t + Duration::from_secs(20)).await), (502, "bad_content_type"));
    w.transport.ok_json("not json");
    assert_eq!(code(ask(&w, "weather", &[("city", "c")], t + Duration::from_secs(30)).await), (502, "bad_payload"));
    // A response under the fetch cap but over the widget payload cap.
    let big = format!("{{\"x\":\"{}\"}}", "a".repeat(super::gateway::MAX_PAYLOAD_BYTES + 10));
    w.transport.push(Ok(RawResponse { status: 200, content_type: Some("application/json".into()), body: big.into_bytes(), ..Default::default() }));
    // (the channel's own max_bytes default is 256 KiB, so the fetcher already refuses it)
    let r = ask(&w, "weather", &[("city", "d")], t + Duration::from_secs(40)).await;
    assert!(matches!(code(r), (502, _)));
    // Text channels are wrapped, not interpreted.
    w.transport.push(Ok(RawResponse { status: 200, content_type: Some("text/plain; charset=utf-8".into()), body: b"hello".to_vec(), ..Default::default() }));
    let r = ask(&w, "text", &[], t + Duration::from_secs(100)).await.unwrap();
    assert_eq!(r.payload, serde_json::json!({ "content_type": "text/plain", "text": "hello" }));
    w.transport.push(Ok(RawResponse { status: 200, content_type: Some("text/plain".into()), body: vec![0xff, 0xfe], ..Default::default() }));
    assert_eq!(code(ask(&w, "text", &[], t + Duration::from_secs(200)).await), (502, "bad_payload"));
}

#[tokio::test]
async fn request_rate_and_upstream_interval_are_limited() {
    let config = GatewayConfig { per_addon_rpm: 5, ..GatewayConfig::default() };
    let w = world_with(channels_json(), config);
    let t = Instant::now();
    w.transport.ok_json("{\"n\":1}");
    ask(&w, "weather", &[("city", "a")], t).await.unwrap();
    // Different params right away: the channel's min interval (1 s) blocks the upstream call (no stale entry for it).
    let e = ask(&w, "weather", &[("city", "b")], t).await.unwrap_err();
    assert_eq!((e.status, e.code), (429, "rate_limited"));
    // The same params are served from cache and still count against the per-add-on cap.
    for _ in 0..3 {
        ask(&w, "weather", &[("city", "a")], t).await.unwrap();
    }
    let e = ask(&w, "weather", &[("city", "a")], t).await.unwrap_err();
    assert_eq!((e.status, e.code), (429, "rate_limited"));
    assert_eq!(w.transport.calls(), 1);
    // The window rolls over.
    ask(&w, "weather", &[("city", "a")], t + Duration::from_secs(61)).await.unwrap();
}

#[tokio::test]
async fn cross_add_on_channel_without_a_publisher_is_refused() {
    let w = world();
    // Declared and granted, but the named publisher is not installed (full both-ways tests: provider_tests.rs).
    assert_eq!(code(ask(&w, "calendar", &[], Instant::now()).await), (503, "publisher_unavailable"));
    assert_eq!(code(ask(&w, "calendar", &[("x", "1")], Instant::now()).await), (400, "bad_params"));
    // Without the capability in the grant it is refused before anything else.
    let state_path = w.store.root().join(ID).join("state.json");
    let state = std::fs::read_to_string(&state_path).unwrap();
    std::fs::write(&state_path, state.replace("\"host_api_read\"", "\"config_read\"")).unwrap();
    assert_eq!(code(ask(&w, "calendar", &[], Instant::now()).await), (403, "not_granted"));
}

#[tokio::test]
async fn disabled_add_on_gets_no_data_and_the_http_layer_unloads_it() {
    let w = world();
    w.transport.ok_json("{}");
    ask(&w, "weather", &[("city", "x")], Instant::now()).await.unwrap();
    w.store.set_enabled(ID, false, now()).map_err(|f| f.error).unwrap();
    assert_eq!(code(ask(&w, "weather", &[("city", "x")], Instant::now()).await), (410, "inactive"));
    let r = serve_data(&w.rt, ID, "weather", Some("city=x")).await;
    assert_eq!(r.status(), StatusCode::GONE);
    // HTTP layer: query handling.
    w.store.set_enabled(ID, true, now()).map_err(|f| f.error).unwrap();
    assert_eq!(serve_data(&w.rt, ID, "weather", Some("city=a&city=b")).await.status(), 400, "duplicate parameters are refused");
    assert_eq!(serve_data(&w.rt, ID, "weather", Some(&format!("city={}", "x".repeat(3000)))).await.status(), 400);
}

#[tokio::test]
async fn addon_channel_etag_304_and_invalidation() {
    let _cache_lock = crate::response_cache::TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    crate::response_cache::reset_for_test();

    let w = world();
    w.transport.ok_json(r#"{"temp":72}"#);
    let first = serve_data_with_headers(&w.rt, ID, "weather", Some("city=x"), &HeaderMap::new()).await;
    assert_eq!(first.status(), StatusCode::OK);
    let etag = first.headers()[header::ETAG].to_str().unwrap().to_string();
    assert!(etag.starts_with('"') && etag.len() == 66);
    let body = axum::body::to_bytes(first.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["payload"]["temp"], 72);

    let mut cond = HeaderMap::new();
    cond.insert(header::IF_NONE_MATCH, format!("W/{etag}").parse().unwrap());
    let matched = serve_data_with_headers(&w.rt, ID, "weather", Some("city=x"), &cond).await;
    assert_eq!(matched.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(matched.headers()[header::ETAG], etag);
    let empty = axum::body::to_bytes(matched.into_body(), usize::MAX).await.unwrap();
    assert!(empty.is_empty());

    let public_first = channel_response_for_test(
        "screentra.weather",
        "forecast",
        true,
        "lat=1&lon=2",
        &HeaderMap::new(),
        serde_json::json!({"temp": 70}),
        "2026-12-26T00:00:00Z",
    );
    assert_eq!(public_first.status(), StatusCode::OK);
    let public_etag = public_first.headers()[header::ETAG].to_str().unwrap().to_string();
    let mut public_cond = HeaderMap::new();
    public_cond.insert(header::IF_NONE_MATCH, public_etag.parse().unwrap());
    let public_304 = channel_response_for_test(
        "screentra.weather",
        "forecast",
        true,
        "lat=1&lon=2",
        &public_cond,
        serde_json::json!({"temp": 70}),
        "2026-12-26T00:00:00Z",
    );
    assert_eq!(public_304.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(public_304.headers()[header::ETAG], public_etag);

    crate::response_cache::invalidate_addon("screentra.weather");
    let public_after = channel_response_for_test(
        "screentra.weather",
        "forecast",
        true,
        "lat=1&lon=2",
        &public_cond,
        serde_json::json!({"temp": 71}),
        "2026-12-26T00:01:00Z",
    );
    assert_eq!(public_after.status(), StatusCode::OK);
    let new_public_etag = public_after.headers()[header::ETAG].to_str().unwrap().to_string();
    assert_ne!(new_public_etag, public_etag);

    crate::response_cache::invalidate_addon(ID);
    w.store.set_enabled(ID, false, now()).map_err(|f| f.error).unwrap();
    let disabled = serve_data_with_headers(&w.rt, ID, "weather", Some("city=x"), &cond).await;
    assert_eq!(disabled.status(), StatusCode::GONE);

    let public_missing = serve_public_data_with_headers(
        &w.rt,
        ID,
        "weather",
        Some("city=x"),
        &public_cond,
    )
    .await;
    assert_ne!(public_missing.status(), StatusCode::NOT_MODIFIED);
    crate::response_cache::reset_for_test();
}

// ---- secrets store, limits ----------------------------------------------------

#[cfg(unix)]
#[test]
fn file_secrets_refuse_unsafe_files_and_foreign_names() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp_dir("secrets");
    let dir = root.join(ID);
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: &str, body: &[u8], mode: u32| {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    write("good", b"value\n", 0o600);
    write("loose", b"value", 0o644);
    write("empty", b"", 0o600);
    write("ctrl", b"a\x01b", 0o600);
    let store = FileSecrets::new(root.to_path_buf());
    assert_eq!(store.get(ID, "good").as_deref(), Some("value"));
    assert!(store.get(ID, "loose").is_none(), "group/world readable secrets are refused");
    assert!(store.get(ID, "empty").is_none() && store.get(ID, "ctrl").is_none() && store.get(ID, "missing").is_none());
    std::os::unix::fs::symlink("/etc/hostname", dir.join("link")).unwrap();
    assert!(store.get(ID, "link").is_none());
    for (id, slot) in [("../x", "good"), (ID, "../good"), (ID, "Good"), (ID, ""), ("acme.other", "good"), (ID, "go/od")] {
        assert!(store.get(id, slot).is_none(), "{id:?} {slot:?}");
    }
}

#[test]
fn limiters_and_cache_are_bounded() {
    use super::limits::*;
    let t = Instant::now();
    let r = RateLimiter::default();
    assert!(r.allow("a", t, 2, Duration::from_secs(10)) && r.allow("a", t, 2, Duration::from_secs(10)));
    assert!(!r.allow("a", t, 2, Duration::from_secs(10)));
    assert!(r.allow("b", t, 2, Duration::from_secs(10)), "keys are independent");
    assert!(r.allow("a", t + Duration::from_secs(10), 2, Duration::from_secs(10)));
    let m = MinInterval::default();
    assert!(m.allow("k", t, Duration::from_secs(5)) && !m.allow("k", t + Duration::from_secs(1), Duration::from_secs(5)));
    assert!(m.allow("k", t + Duration::from_secs(5), Duration::from_secs(5)));
    let c: TtlCache<u32> = TtlCache::new(3, 100);
    for i in 0..10u32 {
        c.put(&format!("k{i}"), i, 10, t + Duration::from_millis(i as u64), Duration::from_secs(60));
    }
    assert!(c.len() <= 3, "entry cap");
    assert!(c.get("k9", t).is_some() && c.get("k0", t).is_none(), "oldest evicted first");
    c.put("huge", 1, 1000, t, Duration::from_secs(60));
    assert!(c.get("huge", t).is_none(), "an entry above the byte cap is not stored");
}

#[test]
fn a_hostile_package_is_served_with_the_same_closed_headers() {
    // The widget below tries every escape; the server cannot stop JavaScript from running, but it must
    // never serve it with anything but the sandbox/CSP/permissions headers above, and never from a
    // path outside its own package.
    let w = world();
    let hostile = String::from_utf8(std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/addon-widget-src/web/widget.js")).unwrap()).unwrap();
    assert!(hostile.contains("ScreentraWidget"));
    for path in ["web/index.html", "web/app.js", "web/style.css", "web/logo.svg", "data/blob.bin"] {
        let r = asset(&w, path);
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()[header::CONTENT_SECURITY_POLICY], WIDGET_CSP, "{path}");
        assert_eq!(r.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert!(r.headers().get(header::SET_COOKIE).is_none());
    }
}

// ---- checked-in fixture package ---------------------------------------------

#[tokio::test]
async fn checked_in_hello_widget_package_installs_serves_and_uses_its_declared_channel() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    // Exactly what an administrator would drop into the trust directory and the upload form.
    let trust = Arc::new(TrustStore::load(&root.join("addon-widget"), None, now()).unwrap());
    let package = std::fs::read(root.join("addon-widget/acme.hello-widget.scpkg")).unwrap();
    let store = TestStore::new("rt-fixture");
    let opts = InstallOptions { server_version: SERVER, now: now(), allowed_tiers: &Tier::ALL, allow_downgrade: false, source: "upload", seed: false };
    store.install(&raw(&package), &trust, &opts).map_err(|f| f.error).unwrap();
    let (state, _) = store.set_enabled("acme.hello-widget", true, now()).map_err(|f| f.error).unwrap();
    assert!(state.is_active());
    let digest = state.current_record().unwrap().manifest_sha256.clone();

    // The package contents are the checked-in sources (the fixture cannot silently go stale).
    let src = root.join("addon-widget-src");
    let installed = store.version_dir("acme.hello-widget", "1.0.0").unwrap();
    for file in ["web/index.html", "web/style.css", "web/widget.js", "web/sdk.js"] {
        assert_eq!(std::fs::read(installed.join(file)).unwrap(), std::fs::read(src.join(file)).unwrap(), "{file}");
    }
    // The bundled SDK is the repository's reference SDK.
    let sdk = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("static/js/addon-widget-sdk.js")).unwrap();
    assert_eq!(std::fs::read(src.join("web/sdk.js")).unwrap(), sdk);

    let resolver = Arc::new(MockResolver::default());
    resolver.script("api.hello.example.com", vec![vec!["93.184.216.34"]]);
    let transport = Arc::new(MockTransport::default());
    let loader = Arc::new(AddonLoader::new(PackageStore::new(store.root().to_path_buf()), Arc::new(StaticTrust(trust))));
    let gateway = Gateway::new(loader, Fetcher::new(resolver, transport.clone()), Arc::new(MemorySecrets::default()), GatewayConfig::default());
    let kill_dir = temp_dir("rt-fixture-kill");
    let rt = Arc::new(Runtime::new(gateway, kill_dir.join("addons.disabled")));

    let page = serve_asset(&rt, "acme.hello-widget", &digest, "web/index.html", &HeaderMap::new());
    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(page.headers()[header::CONTENT_SECURITY_POLICY], WIDGET_CSP);
    let body = std::fs::read_to_string(installed.join("web/index.html")).unwrap();
    assert!(!body.contains("<script>") && body.contains("src=\"widget.js\""), "script-src 'self' forbids inline script");
    assert_eq!(serve_asset(&rt, "acme.hello-widget", &digest, "web/widget.js", &HeaderMap::new()).status(), StatusCode::OK);
    assert_eq!(serve_asset(&rt, "acme.hello-widget", &digest, "manifest.json", &HeaderMap::new()).status(), StatusCode::NOT_FOUND, "only declared files");
    assert_eq!(serve_asset(&rt, "acme.hello-widget", &digest, "../acme.hello-widget/manifest.json", &HeaderMap::new()).status(), StatusCode::NOT_FOUND);

    transport.ok_json("{\"greeting\":\"hi\"}");
    let r = rt.gateway.request("acme.hello-widget", "greeting", &params(&[("name", "Ada Lovelace")]), now(), Instant::now()).await.unwrap();
    assert_eq!(r.payload, serde_json::json!({ "greeting": "hi" }));
    assert_eq!(transport.last().url, "https://api.hello.example.com/v1/greeting?name=Ada%20Lovelace");
}

// ---- flag off: nothing changes -------------------------------------------------

#[tokio::test]
async fn with_the_flag_off_every_new_route_answers_404_and_touches_nothing() {
    // The test environment never sets the flag (and the lazily built runtime is process-wide), so
    // this is exactly what a default deployment sees.
    assert!(std::env::var(super::ENV_WIDGETS).is_err(), "run the suite without {}", super::ENV_WIDGETS);
    assert!(super::http::global().is_none());
    let digest = "a".repeat(64);
    let r = super::http::asset_handler(axum::extract::Path((ID.to_string(), digest, "web/index.html".to_string())), HeaderMap::new()).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    assert!(r.headers().get(header::CONTENT_SECURITY_POLICY).is_none(), "no widget headers leak onto the 404");
    let r = super::http::descriptor_handler(axum::extract::Path(ID.to_string())).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    assert!(super::http::data_response(ID, "weather", Some("city=x"), &HeaderMap::new()).await.is_none(), "caller keeps its old behaviour");
}

// Phase 2b: WASM providers, the channel bus, hostile cases.
#[path = "provider_tests.rs"]
mod provider_tests;

// Phase 2c: service-tier supervisor, cgroups, hostile service fixtures.
#[path = "service_tests.rs"]
mod service_tests;
#[path = "camera_tests.rs"]
mod camera_tests;

// Phase 3: the bundled first-party weather add-on end to end.
#[path = "weather_tests.rs"]
mod weather_tests;
#[path = "traffic_tests.rs"]
mod traffic_tests;
