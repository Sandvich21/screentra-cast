//! Loading verified widget packages and serving their files.
//!
//! A request names `(add-on id, manifest digest, path)`.  It is served only if
//! the add-on is installed, **enabled, holding a grant for exactly the installed
//! package, and not revoked** (the signature and revocation state are re-checked
//! against the live trust store on every request), the digest in the URL is the
//! installed manifest's digest (so URLs are content-addressed and a stale URL
//! stops working after an update), the path is a file the signed manifest lists
//! (no other path can be named, so there is nothing to traverse), and the bytes
//! on disk still hash to the digest the manifest lists.

use super::{RuntimeError, HOST_API_VERSION};
use crate::addon_pkg::channels::{
    addon_is_live_media, parse_channels, parse_publications, resolve_addon_player_cache, resolve_player_cache, ChannelDecl,
    PublishDecl,
};
use crate::addon_pkg::manifest::{parse_digest, validate_id, validate_relative_path, PackageManifest, MANIFEST_FILE, SIGNATURE_FILE};
use crate::addon_pkg::store::{Grant, PackageStore, VersionRecord};
use crate::addon_pkg::trust::TrustStore;
use crate::addon_pkg::{sha256_hex, PkgResult};
use chrono::{DateTime, Utc};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Per-file cap for widget assets (bundle cap design 3.7: 5 MiB).
pub const MAX_ASSET_BYTES: u64 = 5 * 1024 * 1024;
const MAX_MANIFEST_READ: u64 = 256 * 1024;

pub trait TrustSource: Send + Sync {
    fn trust(&self, now: DateTime<Utc>) -> PkgResult<Arc<TrustStore>>;
}

pub struct StaticTrust(pub Arc<TrustStore>);

impl TrustSource for StaticTrust {
    fn trust(&self, _now: DateTime<Utc>) -> PkgResult<Arc<TrustStore>> {
        Ok(self.0.clone())
    }
}

type TrustLoader = Box<dyn Fn(DateTime<Utc>) -> PkgResult<TrustStore> + Send + Sync>;

/// The server's trust directory, re-read at most every `ttl` so a revocation list
/// dropped in while running takes effect within seconds.  A load error fails closed.
pub struct LiveTrust {
    loader: TrustLoader,
    ttl: Duration,
    cached: Mutex<Option<(Instant, Arc<TrustStore>)>>,
}

impl LiveTrust {
    pub fn new(loader: TrustLoader, ttl: Duration) -> LiveTrust {
        LiveTrust { loader, ttl, cached: Mutex::new(None) }
    }
}

impl TrustSource for LiveTrust {
    fn trust(&self, now: DateTime<Utc>) -> PkgResult<Arc<TrustStore>> {
        let mut guard = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, store)) = guard.as_ref() {
            if at.elapsed() < self.ttl {
                return Ok(store.clone());
            }
        }
        let fresh = Arc::new((self.loader)(now)?);
        *guard = Some((Instant::now(), fresh.clone()));
        Ok(fresh)
    }
}

/// An add-on that passed every activation check for this request.
pub struct ActiveAddon {
    pub id: String,
    pub record: VersionRecord,
    pub grant: Grant,
    pub manifest: PackageManifest,
    pub channels: Vec<ChannelDecl>,
    pub publications: Vec<PublishDecl>,
    /// Tier of the key that signed the package, as the *live* trust store says now.
    pub signer_tier: crate::addon_pkg::trust::Tier,
    dir: PathBuf,
}

pub struct AddonLoader {
    store: PackageStore,
    trust: Arc<dyn TrustSource>,
}

fn read_limited(path: &std::path::Path, max: u64) -> Result<Vec<u8>, RuntimeError> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| RuntimeError::new(404, "not_found", "file not found"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(RuntimeError::new(500, "integrity", "stored file is not a regular file"));
    }
    if meta.len() > max {
        return Err(RuntimeError::new(413, "too_large", "file is too large"));
    }
    std::fs::read(path).map_err(|_| RuntimeError::new(500, "io", "cannot read stored file"))
}

impl AddonLoader {
    pub fn new(store: PackageStore, trust: Arc<dyn TrustSource>) -> AddonLoader {
        AddonLoader { store, trust }
    }

    /// Ids of every installed v2 add-on (cheap directory listing; callers still `load_active` each one).
    pub fn installed_ids(&self) -> Vec<String> {
        self.store.list().map(|states| states.into_iter().map(|s| s.id).collect()).unwrap_or_default()
    }

    /// Run every activation check.  `404` unknown, `410` known but not active
    /// (disabled, revoked, no grant), `403` grant does not cover this package,
    /// `500` integrity failure, `503` trust store unavailable.
    pub fn load_active(&self, id: &str, now: DateTime<Utc>) -> Result<ActiveAddon, RuntimeError> {
        validate_id(id).map_err(|_| RuntimeError::new(404, "not_found", "add-on not found"))?;
        let state = self
            .store
            .state(id)
            .map_err(|_| RuntimeError::new(500, "io", "cannot read add-on state"))?
            .ok_or_else(|| RuntimeError::new(404, "not_found", "add-on not found"))?;
        let record = state
            .current_record()
            .cloned()
            .ok_or_else(|| RuntimeError::new(410, "inactive", "add-on is not available"))?;
        if !state.enabled || record.revoked {
            return Err(RuntimeError::new(410, "inactive", "add-on is disabled or revoked"));
        }
        let grant = record
            .grant
            .clone()
            .ok_or_else(|| RuntimeError::new(410, "inactive", "add-on has no grant"))?;
        if grant.package_sha256 != record.package_sha256 {
            return Err(RuntimeError::new(403, "grant_mismatch", "grant does not cover the installed package"));
        }
        let dir = self
            .store
            .version_dir(id, &record.version)
            .map_err(|_| RuntimeError::new(500, "io", "bad version directory"))?;
        let manifest_bytes = read_limited(&dir.join(MANIFEST_FILE), MAX_MANIFEST_READ)?;
        let sig_bytes = read_limited(&dir.join(SIGNATURE_FILE), MAX_MANIFEST_READ)?;
        if sha256_hex(&manifest_bytes) != record.manifest_sha256 {
            return Err(RuntimeError::new(500, "integrity", "stored manifest does not match its recorded digest"));
        }
        let trust = self
            .trust
            .trust(now)
            .map_err(|_| RuntimeError::new(503, "trust_unavailable", "trust store is unavailable"))?;
        let key_id = trust
            .check_installed(id, &record.version, &record.package_sha256, &manifest_bytes, &sig_bytes)
            .map_err(|e| RuntimeError::new(410, "inactive", format!("package is no longer trusted ({})", e.code)))?;
        let signer_tier = trust
            .key(&key_id)
            .map(|k| k.tier)
            .ok_or_else(|| RuntimeError::new(410, "inactive", "package is no longer trusted (unknown_key)"))?;
        let manifest = PackageManifest::parse(&manifest_bytes)
            .map_err(|_| RuntimeError::new(500, "integrity", "stored manifest is invalid"))?;
        if manifest.id != id || manifest.version != record.version {
            return Err(RuntimeError::new(500, "integrity", "stored manifest does not match its add-on"));
        }
        let channels = parse_channels(&manifest.capabilities)
            .map_err(|_| RuntimeError::new(500, "integrity", "stored channel declarations are invalid"))?;
        let publications = parse_publications(&manifest.capabilities)
            .map_err(|_| RuntimeError::new(500, "integrity", "stored publication declarations are invalid"))?;
        Ok(ActiveAddon { id: id.to_string(), record, grant, manifest, channels, publications, signer_tier, dir })
    }
}

/// One verified file, ready to send.
pub struct AssetFile {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
    /// The digest the signed manifest lists for this file (hex) — the ETag.
    pub digest: String,
    pub is_html: bool,
}

impl ActiveAddon {
    /// The `{digest}` segment of asset URLs.
    pub fn url_digest(&self) -> &str {
        &self.record.manifest_sha256
    }

    pub fn asset_url(&self, path: &str) -> String {
        format!("/addon-assets/{}/{}/{}", self.id, self.record.manifest_sha256, path)
    }

    /// Read a file named by the signed manifest and verify it against its digest.
    pub fn read_asset(&self, url_digest: &str, path: &str) -> Result<AssetFile, RuntimeError> {
        if url_digest != self.record.manifest_sha256 {
            return Err(RuntimeError::new(404, "not_found", "stale asset url"));
        }
        validate_relative_path(path).map_err(|_| RuntimeError::new(404, "not_found", "asset not found"))?;
        let listed = self
            .manifest
            .files
            .get(path)
            .ok_or_else(|| RuntimeError::new(404, "not_found", "asset not found"))?;
        let expected = parse_digest(listed).map_err(|_| RuntimeError::new(500, "integrity", "manifest digest is invalid"))?;
        let bytes = read_limited(&self.dir.join(path), MAX_ASSET_BYTES)?;
        if sha256_hex(&bytes) != expected {
            return Err(RuntimeError::new(500, "integrity", "file does not match its signed digest"));
        }
        let content_type = media_type(path);
        Ok(AssetFile { bytes, content_type, digest: expected.to_string(), is_html: content_type.starts_with("text/html") })
    }

    /// Copy every file of the signed manifest into `dest`, verifying each against its signed digest (the files the
    /// service tier executes are the verified ones, never a re-read of the store).  `exec` files get mode 0755,
    /// everything else 0644.  Returns the number of bytes written.
    pub fn stage_to(&self, dest: &std::path::Path, exec: &[String]) -> Result<u64, RuntimeError> {
        use std::os::unix::fs::PermissionsExt;
        const MAX_FILE: u64 = 64 * 1024 * 1024;
        const MAX_TOTAL: u64 = 256 * 1024 * 1024;
        let io = |_| RuntimeError::new(500, "io", "cannot stage package files");
        let mut total = 0u64;
        for (path, listed) in &self.manifest.files {
            validate_relative_path(path).map_err(|_| RuntimeError::new(500, "integrity", "bad file path"))?;
            let expected = parse_digest(listed).map_err(|_| RuntimeError::new(500, "integrity", "manifest digest is invalid"))?;
            let bytes = read_limited(&self.dir.join(path), MAX_FILE)?;
            if sha256_hex(&bytes) != expected {
                return Err(RuntimeError::new(500, "integrity", "file does not match its signed digest"));
            }
            total += bytes.len() as u64;
            if total > MAX_TOTAL {
                return Err(RuntimeError::new(413, "too_large", "package is too large to stage"));
            }
            let target = dest.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(io)?;
            }
            std::fs::write(&target, &bytes).map_err(io)?;
            let mode = if exec.iter().any(|e| e == path) { 0o755 } else { 0o644 };
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode)).map_err(io)?;
        }
        Ok(total)
    }

    /// What the host shell needs to mount this add-on's widgets.  Never contains
    /// URL templates, hosts, secret slots or grants' internals.
    pub fn descriptor(&self) -> serde_json::Value {
        let components: Vec<_> = self
            .manifest
            .components
            .iter()
            .filter(|c| c.kind == "widget")
            .filter_map(|c| c.entry.as_ref().map(|entry| (c, entry)))
            .map(|(c, entry)| serde_json::json!({ "id": c.id, "frame_url": self.asset_url(entry) }))
            .collect();
        let live_media = addon_is_live_media(&self.manifest, &self.channels);
        let addon_cache = resolve_addon_player_cache(&self.manifest, &self.channels);
        let channels: Vec<_> = self
            .channels
            .iter()
            .map(|c| {
                let player_cache = resolve_player_cache(
                    self.manifest.player_cache,
                    c.declared_player_cache(),
                    live_media,
                    c.has_cache_s(),
                )
                .as_str();
                match c {
                    ChannelDecl::Http(h) => serde_json::json!({
                        "name": h.name, "type": "http", "params": h.params.keys().collect::<Vec<_>>(),
                        "cache_s": h.cache_s, "min_interval_s": h.min_interval_s,
                        "player_cache": player_cache,
                        "granted": self.grant.capabilities.iter().any(|g| g == c.required_capability()),
                    }),
                    ChannelDecl::Provider(p) => serde_json::json!({
                        "name": p.name, "type": "provider", "params": p.params.keys().collect::<Vec<_>>(),
                        "cache_s": p.cache_s, "min_interval_s": p.min_interval_s, "schedule_s": p.schedule_s,
                        "public": p.public,
                        "player_cache": player_cache,
                        "granted": self.grant.capabilities.iter().any(|g| g == c.required_capability()),
                    }),
                    ChannelDecl::Internal(i) => serde_json::json!({
                        "name": i.name, "type": "internal",
                        "player_cache": player_cache,
                        "granted": self.grant.capabilities.iter().any(|g| g == c.required_capability()),
                    }),
                }
            })
            .collect();
        serde_json::json!({
            "id": self.id,
            "name": self.manifest.name,
            "version": self.record.version,
            "digest": self.record.manifest_sha256,
            "host_api": HOST_API_VERSION,
            "player_cache": addon_cache.as_str(),
            "components": components,
            "channels": channels,
            "providers_approved": self.grant.has_approval(crate::addon_pkg::store::APPROVAL_PROVIDERS),
            "limits": host_limits_json(),
        })
    }

    /// What `/api/addons/{id}/public` shows an anonymous caller: `None` unless the package is signed by a
    /// first-party key (live trust) and declares a public provider channel (or is a channel-less widget add-on,
    /// Phase 5); only public channels are listed.
    pub fn public_descriptor(&self) -> Option<serde_json::Value> {
        if self.signer_tier != crate::addon_pkg::trust::Tier::FirstParty {
            return None;
        }
        let mut d = self.descriptor();
        let public: Vec<serde_json::Value> = d["channels"]
            .as_array()
            .map(|a| a.iter().filter(|c| c["public"] == true).cloned().collect())
            .unwrap_or_default();
        // A first-party add-on that declares no channels at all but ships a widget (the camera add-on: its data
        // arrives through the media route, not a provider) is still mountable by a player; add-ons whose channels
        // are all non-public stay hidden.
        let widget_only = self.channels.is_empty() && d["components"].as_array().is_some_and(|c| !c.is_empty());
        if public.is_empty() && !widget_only {
            return None;
        }
        d["channels"] = serde_json::Value::Array(public);
        d["public"] = serde_json::Value::Bool(true);
        if let Some(map) = d.as_object_mut() {
            map.remove("providers_approved");
        }
        Some(d)
    }
}

pub fn host_limits_json() -> serde_json::Value {
    serde_json::json!({
        "max_message_bytes": 16 * 1024,
        // Phase 4: what a provider channel may hand a widget (http channels keep MAX_PAYLOAD_BYTES).
        "max_payload_bytes": crate::addon_pkg::manifest::MAX_PROVIDER_OUTPUT_KB as usize * 1024,
        "messages_per_second": 20,
        "log_per_second": 5,
        "heartbeat_ms": 5000,
    })
}

pub fn media_type(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// `Content-Security-Policy` for every widget asset.  `sandbox` without
/// `allow-same-origin` forces an opaque origin even if the file is opened directly;
/// there is no `connect-src`, so the widget cannot fetch/XHR/WebSocket anywhere;
/// forms, frames, workers, objects and `<base>` are closed.
pub const WIDGET_CSP: &str = "sandbox allow-scripts; default-src 'none'; script-src 'self'; \
style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; media-src 'none'; \
connect-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; object-src 'none'; \
manifest-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";

/// Every feature name Chromium's Permissions-Policy parser recognises and that gives a frame some power.  Names the
/// browser does not know (ambient-light-sensor, battery, bluetooth, document-domain, web-share) were removed: Chrome
/// logs "Unrecognized feature" for each and ignores them, so they protected nothing.  (A sandboxed opaque-origin
/// frame cannot set `document.domain` anyway; Web Bluetooth/Share need a permission prompt that `allow=""` and the
/// absence of `allow-same-origin`/user activation already block.)
const DENIED_FEATURES: &[&str] = &[
    "accelerometer", "autoplay", "camera", "clipboard-read", "clipboard-write", "display-capture", "encrypted-media",
    "fullscreen", "gamepad", "geolocation", "gyroscope", "hid", "idle-detection", "local-fonts", "magnetometer",
    "microphone", "midi", "payment", "picture-in-picture", "publickey-credentials-get", "screen-wake-lock", "serial",
    "sync-xhr", "usb", "xr-spatial-tracking",
];

/// `Permissions-Policy`: every powerful feature denied.  Camera, microphone and
/// speaker access is never delegated to widget JavaScript — hardware belongs to
/// the host (design 3.1), so a granted `camera_capture` does **not** relax this.
pub fn permissions_policy() -> String {
    DENIED_FEATURES.iter().map(|f| format!("{f}=()")).collect::<Vec<_>>().join(", ")
}
