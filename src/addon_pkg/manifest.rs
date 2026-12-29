//! Package manifest, schema version 2 (additive to the v1 add-on manifest).
//!
//! Unknown top-level fields are rejected, every path is relative and normalized,
//! and every shipped file is listed in `files` with its SHA-256.  Because the
//! package signature covers the exact manifest bytes, it transitively covers
//! every byte of every file.

use super::semver::Version;
use super::{PkgError, PkgResult};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SCHEMA_VERSION: u32 = 2;
pub const MANIFEST_FILE: &str = "manifest.json";
pub const SIGNATURE_FILE: &str = "manifest.sig";
pub const SIGNING_FORMAT: &str = "screentra-pkg-1";
pub const HOST_API_VERSION: &str = "1";
/// Add-on ids under this prefix are reserved for first-party signing keys.
pub const RESERVED_ID_PREFIX: &str = "screentra";

pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;

/// Rendered size cap of one capability's parameters.  Egress declarations get more room (Phase 4: the traffic
/// add-on declares the core's 58 upstream channels, ~14 KiB); everything else keeps the Phase 1 cap of 8 KiB.
pub const MAX_CAPABILITY_PARAMS_BYTES: usize = 8 * 1024;
pub const MAX_EGRESS_PARAMS_BYTES: usize = 32 * 1024;

pub fn max_capability_params_bytes(kind: &str) -> usize {
    if kind == "network_egress" { MAX_EGRESS_PARAMS_BYTES } else { MAX_CAPABILITY_PARAMS_BYTES }
}
pub const MAX_ID_LEN: usize = 64;
pub const MAX_PATH_LEN: usize = 240;
pub const MAX_FILES: usize = 2_000;
const MAX_COMPONENTS: usize = 64;
const MAX_CAPABILITIES: usize = 64;
const MAX_CAPABILITY_PARAMS: usize = 16;

pub const KNOWN_CAPABILITIES: &[&str] = &[
    "host_api_read",
    "addon_storage",
    "camera_capture",
    "microphone_capture",
    "speaker_output",
    "local_inference",
    "network_egress",
    "events_subscribe",
    "events_publish",
    "secret",
    "widget_provide",
    "config_read",
    "service_runtime",
    "network_connect",
];

/// Capabilities that run code against hardware, models or the LAN.  Never
/// approved implicitly by an administrator "enable" click.
pub const HIGH_RISK_CAPABILITIES: &[&str] =
    &["camera_capture", "microphone_capture", "speaker_output", "local_inference", "network_connect"];

const COMPONENT_TYPES: &[&str] = &["widget", "service", "provider"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Publisher {
    pub name: String,
    #[serde(default)]
    pub key_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Compat {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_server_version: Option<String>,
    /// Exclusive upper bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_server_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_api: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Component {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// argv only, never a shell string; `exec[0]` must be a shipped file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exec: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub widget_types: Vec<serde_json::Value>,
    /// Provider components only (Phase 3): a larger per-call fuel budget than the host default
    /// (20 M), 1 M–200 M.  Part of the signed manifest, so an administrator approves it with the package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<ComponentLimits>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct ComponentLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fuel: Option<u64>,
    /// Phase 4: linear-memory cap in MiB (host default 16, 1–256).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u64>,
    /// Phase 4: host `fetch` calls per provider call (host default 4, 1–32; a batch counts once and holds ≤ 64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetches: Option<u32>,
    /// Phase 4: overall wall-clock cap per call in seconds, including upstream waits (host default 30, 5–120).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
    /// Phase 4: largest answer a provider call may return, in KiB (host default 256, 1–1024; the helper's hard
    /// cap is 1 MiB).  Also the cap on what its channels hand to a widget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_kb: Option<u64>,
}

pub const MIN_PROVIDER_FUEL: u64 = 1_000_000;
pub const MAX_PROVIDER_FUEL: u64 = 2_000_000_000;
pub const MAX_PROVIDER_MEMORY_MB: u64 = 256;
pub const MAX_PROVIDER_FETCHES: u32 = 32;
pub const MAX_PROVIDER_TIMEOUT_S: u64 = 120;
pub const MAX_PROVIDER_OUTPUT_KB: u64 = 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Capability {
    pub kind: String,
    /// Kind-specific parameters (scope, target, quota, allow-lists...).
    #[serde(flatten)]
    pub params: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Signing {
    pub format: String,
}

/// How players may keep the last successful answer for an add-on channel.
/// Channel-level values override the add-on default when both are set.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum PlayerCachePolicy {
    #[serde(rename = "cacheable")]
    Cacheable,
    #[serde(rename = "live-only")]
    LiveOnly,
}

impl PlayerCachePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            PlayerCachePolicy::Cacheable => "cacheable",
            PlayerCachePolicy::LiveOnly => "live-only",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PackageManifest {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<Publisher>,
    #[serde(default)]
    pub compat: Compat,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<Component>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<Capability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_schema: Option<serde_json::Value>,
    /// Optional player-side cache policy for this add-on.  Omitted on signed
    /// packages; the host then infers cacheable vs live-only from the channels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_cache: Option<PlayerCachePolicy>,
    /// `path -> "sha256:<lowercase hex>"` for every file except the manifest and signature.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing: Option<Signing>,
}

fn invalid(message: impl Into<String>) -> PkgError {
    PkgError::new("invalid_manifest", message)
}

pub fn validate_id(id: &str) -> PkgResult<()> {
    let ok = !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && id.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && !id.ends_with('.')
        && !id.contains("..");
    if ok {
        Ok(())
    } else {
        Err(invalid("add-on id must be 1-64 chars of [a-z0-9.-], start alphanumeric, no '..'"))
    }
}

/// Validate a package-relative file path: normalized, no traversal, no
/// backslashes or control characters, bounded length.  Returns the path unchanged.
pub fn validate_relative_path(path: &str) -> PkgResult<()> {
    let bad = |why: &str| PkgError::new("invalid_path", format!("invalid package path ({why})"));
    if path.is_empty() || path.len() > MAX_PATH_LEN {
        return Err(bad("length"));
    }
    if path.starts_with('/') || path.ends_with('/') || path.contains('\\') || path.contains("//") {
        return Err(bad("shape"));
    }
    if path.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(bad("control character"));
    }
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(bad("traversal"));
        }
        // Windows drive-letter style components (`C:`) never belong in a package.
        if part.len() >= 2 && part.as_bytes()[1] == b':' && part.as_bytes()[0].is_ascii_alphabetic() {
            return Err(bad("drive letter"));
        }
    }
    Ok(())
}

pub fn parse_digest(value: &str) -> PkgResult<&str> {
    let hex = value
        .strip_prefix("sha256:")
        .ok_or_else(|| invalid("file digest must be 'sha256:<hex>'"))?;
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        Ok(hex)
    } else {
        Err(invalid("file digest must be 64 lowercase hex digits"))
    }
}

impl PackageManifest {
    pub fn parse(bytes: &[u8]) -> PkgResult<PackageManifest> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(invalid("manifest is too large"));
        }
        let manifest: PackageManifest =
            serde_json::from_slice(bytes).map_err(|e| invalid(format!("manifest is not valid: {e}")))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn capability_kinds(&self) -> Vec<String> {
        let mut kinds: Vec<String> = self.capabilities.iter().map(|c| c.kind.clone()).collect();
        kinds.sort();
        kinds.dedup();
        kinds
    }

    /// True when approving this package means letting it run code against
    /// hardware, models, the LAN or as a service.
    pub fn is_high_risk(&self) -> bool {
        self.capabilities.iter().any(|c| HIGH_RISK_CAPABILITIES.contains(&c.kind.as_str()))
            || self.components.iter().any(|c| c.kind == "service")
    }

    pub fn validate(&self) -> PkgResult<()> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(invalid(format!("unsupported schema_version {}", self.schema_version)));
        }
        validate_id(&self.id)?;
        if self.name.trim().is_empty() || self.name.chars().count() > 80 || self.name.chars().any(char::is_control) {
            return Err(invalid("name must be 1-80 printable characters"));
        }
        if self.description.chars().count() > 500 {
            return Err(invalid("description is too long"));
        }
        Version::parse(&self.version)?;
        for version in [
            &self.compat.min_server_version,
            &self.compat.max_server_version,
            &self.compat.min_client_version,
        ]
        .into_iter()
        .flatten()
        {
            Version::parse(version)?;
        }
        if let Some(host_api) = &self.compat.host_api {
            if host_api != HOST_API_VERSION {
                return Err(invalid(format!("unsupported host_api '{host_api}'")));
            }
        }
        if let Some(signing) = &self.signing {
            if signing.format != SIGNING_FORMAT {
                return Err(invalid("unsupported signing format"));
            }
        }
        if let Some(publisher) = &self.publisher {
            if publisher.name.trim().is_empty() || publisher.name.chars().count() > 80 {
                return Err(invalid("publisher name must be 1-80 characters"));
            }
        }
        if self.files.len() > MAX_FILES {
            return Err(invalid("too many files"));
        }
        let mut lowered = BTreeSet::new();
        for (path, digest) in &self.files {
            validate_relative_path(path)?;
            if path == MANIFEST_FILE || path == SIGNATURE_FILE {
                return Err(invalid("manifest files must not list themselves"));
            }
            // Case-insensitive collisions would extract to one file on some filesystems.
            if !lowered.insert(path.to_ascii_lowercase()) {
                return Err(invalid("file paths collide when case-folded"));
            }
            parse_digest(digest)?;
        }
        if self.components.len() > MAX_COMPONENTS || self.capabilities.len() > MAX_CAPABILITIES {
            return Err(invalid("too many components or capabilities"));
        }
        let mut component_ids = BTreeSet::new();
        for component in &self.components {
            if !COMPONENT_TYPES.contains(&component.kind.as_str()) {
                return Err(invalid(format!("unknown component type '{}'", component.kind)));
            }
            validate_id(&component.id)?;
            if !component_ids.insert(component.id.as_str()) {
                return Err(invalid("duplicate component id"));
            }
            if let Some(entry) = &component.entry {
                validate_relative_path(entry)?;
                if !self.files.contains_key(entry) {
                    return Err(invalid("component entry is not a listed file"));
                }
            }
            if component.kind == "service" {
                let program = component.exec.first().ok_or_else(|| invalid("service needs an exec argv"))?;
                if !self.files.contains_key(program) {
                    return Err(invalid("service exec[0] is not a listed file"));
                }
                if component.exec.len() > 32 || component.exec.iter().any(|a| a.len() > 256 || a.contains('\0')) {
                    return Err(invalid("service exec argv is too large"));
                }
            } else if !component.exec.is_empty() {
                return Err(invalid("only service components may declare exec"));
            }
        }
        for capability in &self.capabilities {
            if !KNOWN_CAPABILITIES.contains(&capability.kind.as_str()) {
                return Err(invalid(format!("unknown capability '{}'", capability.kind)));
            }
            if capability.params.len() > MAX_CAPABILITY_PARAMS {
                return Err(invalid("too many capability parameters"));
            }
            // A manifest never carries secrets, URLs with credentials or host paths.
            let rendered = serde_json::to_string(&capability.params).unwrap_or_default();
            if rendered.len() > max_capability_params_bytes(&capability.kind) {
                return Err(invalid("capability parameters are too large"));
            }
        }
        // Declared widget data channels (Phase 2a): the same rules the host enforces.
        let channels = super::channels::parse_channels(&self.capabilities)?;
        super::channels::parse_publications(&self.capabilities)?;
        // WASM providers (Phase 2b): a provider component is exactly one listed `.wasm` file, and a
        // provider-backed channel can only name such a component of this same package.
        for component in self.components.iter().filter(|c| c.kind == "provider") {
            let entry = component.entry.as_deref().ok_or_else(|| invalid("a provider component needs a .wasm entry"))?;
            if !entry.ends_with(".wasm") {
                return Err(invalid("a provider component's entry must be a .wasm file"));
            }
            if let Some(limits) = component.limits.as_ref() {
                if limits.fuel.is_some_and(|f| !(MIN_PROVIDER_FUEL..=MAX_PROVIDER_FUEL).contains(&f)) {
                    return Err(invalid("a provider's fuel limit must be 1000000-2000000000"));
                }
                if limits.memory_mb.is_some_and(|m| !(1..=MAX_PROVIDER_MEMORY_MB).contains(&m)) {
                    return Err(invalid("a provider's memory_mb must be 1-256"));
                }
                if limits.fetches.is_some_and(|f| !(1..=MAX_PROVIDER_FETCHES).contains(&f)) {
                    return Err(invalid("a provider's fetches limit must be 1-32"));
                }
                if limits.timeout_s.is_some_and(|s| !(5..=MAX_PROVIDER_TIMEOUT_S).contains(&s)) {
                    return Err(invalid("a provider's timeout_s must be 5-120"));
                }
                if limits.output_kb.is_some_and(|k| !(1..=MAX_PROVIDER_OUTPUT_KB).contains(&k)) {
                    return Err(invalid("a provider's output_kb must be 1-1024"));
                }
            }
        }
        if self.components.iter().any(|c| c.kind != "provider" && c.limits.is_some()) {
            return Err(invalid("only provider components may declare limits"));
        }
        // Service tier (Phase 2c): declarations must name service components of this package.
        let services = super::service::parse_services(&self.capabilities)?;
        let targets = super::service::parse_targets(&self.capabilities)?;
        let is_service = |id: &str| self.components.iter().any(|c| c.kind == "service" && c.id == id);
        if let Some(s) = services.iter().find(|s| !is_service(&s.component)) {
            return Err(invalid(format!("service_runtime names '{}', which is not a service component", s.component)));
        }
        if let Some(t) = targets.iter().find(|t| !is_service(&t.component)) {
            return Err(invalid(format!("network target '{}' names '{}', which is not a service component", t.name, t.component)));
        }
        for decl in &channels {
            if let super::channels::ChannelDecl::Provider(p) = decl {
                if !self.components.iter().any(|c| c.kind == "provider" && c.id == p.component) {
                    return Err(invalid(format!("channel '{}' names a provider component that does not exist", p.name)));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> PackageManifest {
        serde_json::from_value(serde_json::json!({
            "schema_version": 2, "id": "acme.air", "name": "Air", "version": "1.0.0",
            "files": { "web/index.html": format!("sha256:{}", "a".repeat(64)) }
        }))
        .unwrap()
    }

    #[test]
    fn accepts_a_minimal_manifest_and_round_trips() {
        let manifest = base();
        manifest.validate().unwrap();
        let bytes = serde_json::to_vec(&manifest).unwrap();
        assert_eq!(PackageManifest::parse(&bytes).unwrap(), manifest);
    }

    #[test]
    fn rejects_unknown_fields_and_wrong_schema() {
        let mut value = serde_json::to_value(base()).unwrap();
        value["surprise"] = serde_json::json!(1);
        assert!(PackageManifest::parse(value.to_string().as_bytes()).is_err());
        let mut manifest = base();
        manifest.schema_version = 1;
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn parses_player_cache_and_rejects_invalid_values() {
        let mut value = serde_json::to_value(base()).unwrap();
        value["player_cache"] = serde_json::json!("cacheable");
        let parsed = PackageManifest::parse(value.to_string().as_bytes()).unwrap();
        assert_eq!(parsed.player_cache, Some(PlayerCachePolicy::Cacheable));
        value["player_cache"] = serde_json::json!("live-only");
        let parsed = PackageManifest::parse(value.to_string().as_bytes()).unwrap();
        assert_eq!(parsed.player_cache, Some(PlayerCachePolicy::LiveOnly));
        value["player_cache"] = serde_json::json!("forever");
        assert!(PackageManifest::parse(value.to_string().as_bytes()).is_err());
        value["player_cache"] = serde_json::json!("Cacheable");
        assert!(PackageManifest::parse(value.to_string().as_bytes()).is_err());
        // Omitted on existing signed packages: still valid, field stays unset.
        let omitted = PackageManifest::parse(serde_json::to_vec(&base()).unwrap().as_slice()).unwrap();
        assert_eq!(omitted.player_cache, None);
    }

    #[test]
    fn rejects_bad_ids_paths_and_digests() {
        for id in ["", "Acme", "a..b", "-a", "a.", "a/b", "a b", &"a".repeat(65)] {
            let mut m = base();
            m.id = id.to_string();
            assert!(m.validate().is_err(), "{id:?}");
        }
        for path in ["../x", "/abs", "a/../b", "a//b", "a\\b", "./a", "a/", "C:/x", "a\u{0}b", ""] {
            assert!(validate_relative_path(path).is_err(), "{path:?}");
        }
        assert!(validate_relative_path("web/app.js").is_ok());
        for digest in ["sha256:ABC", "md5:00", &format!("sha256:{}", "A".repeat(64)), &format!("sha256:{}", "a".repeat(63))] {
            assert!(parse_digest(digest).is_err(), "{digest:?}");
        }
    }

    #[test]
    fn rejects_case_collisions_self_listing_and_dangling_entries() {
        let mut m = base();
        m.files.insert("Web/Index.html".into(), format!("sha256:{}", "b".repeat(64)));
        assert!(m.validate().is_err());
        let mut m = base();
        m.files.insert("manifest.json".into(), format!("sha256:{}", "b".repeat(64)));
        assert!(m.validate().is_err());
        let mut m = base();
        m.components.push(Component {
            kind: "widget".into(), id: "w".into(), entry: Some("missing.html".into()),
            target: None, runtime: None, exec: vec![], widget_types: vec![], limits: None,
        });
        assert!(m.validate().is_err());
    }

    #[test]
    fn service_components_need_listed_argv_and_capabilities_must_be_known() {
        let mut m = base();
        m.components.push(Component {
            kind: "service".into(), id: "svc".into(), entry: None, target: Some("server".into()),
            runtime: Some("systemd".into()), exec: vec!["bin/run".into()], widget_types: vec![], limits: None,
        });
        assert!(m.validate().is_err());
        m.files.insert("bin/run".into(), format!("sha256:{}", "c".repeat(64)));
        m.validate().unwrap();
        assert!(m.is_high_risk());
        let mut m = base();
        m.capabilities.push(Capability { kind: "root_shell".into(), params: BTreeMap::new() });
        assert!(m.validate().is_err());
        let mut m = base();
        m.capabilities.push(Capability { kind: "camera_capture".into(), params: BTreeMap::new() });
        m.validate().unwrap();
        assert!(m.is_high_risk());
    }

    #[test]
    fn service_runtime_and_network_targets_are_validated() {
        use serde_json::json;
        let mut m = base();
        m.components.push(Component {
            kind: "service".into(), id: "ingest".into(), entry: None, target: None, runtime: None,
            exec: vec!["bin/run".into()], widget_types: vec![], limits: None,
        });
        m.files.insert("bin/run".into(), format!("sha256:{}", "c".repeat(64)));
        let cap = |kind: &str, key: &str, v: serde_json::Value| Capability { kind: kind.into(), params: BTreeMap::from([(key.to_string(), v)]) };
        let with = |caps: Vec<Capability>| {
            let mut m = m.clone();
            m.capabilities = caps;
            m.validate()
        };
        let rt = |v| cap("service_runtime", "services", v);
        let nc = |v| cap("network_connect", "targets", v);
        with(vec![rt(json!([{ "component": "ingest", "memory_mb": 512, "restart": "always", "health_silence_s": 30 }])),
                  nc(json!([{ "name": "cam1", "component": "ingest", "host": "192.168.1.20", "port": 554 },
                            { "name": "cam2", "component": "ingest", "host": "cam2.lan", "port": 8554 }]))]).unwrap();
        for bad in [
            rt(json!([{ "component": "nope" }])),
            rt(json!([{ "component": "ingest", "memory_mb": 8 }])),
            rt(json!([{ "component": "ingest", "memory_mb": 99999 }])),
            rt(json!([{ "component": "ingest", "restart": "sometimes" }])),
            rt(json!([{ "component": "ingest", "health_silence_s": 2 }])),
            rt(json!([{ "component": "ingest", "surprise": 1 }])),
            rt(json!([{ "component": "ingest" }, { "component": "ingest" }])),
            nc(json!([{ "name": "c", "component": "ingest", "host": "CAM.lan", "port": 554 }])),
            nc(json!([{ "name": "c", "component": "ingest", "host": "a b", "port": 554 }])),
            nc(json!([{ "name": "c", "component": "ingest", "host": "http://x", "port": 554 }])),
            nc(json!([{ "name": "c", "component": "ingest", "host": "10.0.0.1", "port": 0 }])),
            nc(json!([{ "name": "c", "component": "ingest", "host": "10.0.0.1", "port": 70000 }])),
            nc(json!([{ "name": "c", "component": "widget-x", "host": "10.0.0.1", "port": 80 }])),
            nc(json!([{ "name": "c", "component": "ingest", "host": "10.0.0.1", "port": 80, "path": "/x" }])),
            nc(json!([{ "name": "c", "component": "ingest", "host": "10.0.0.1", "port": 80 }, { "name": "c", "component": "ingest", "host": "10.0.0.2", "port": 80 }])),
        ] {
            assert!(with(vec![bad.clone()]).is_err(), "{bad:?}");
        }
        let nine: Vec<_> = (0..9).map(|i| json!({ "name": format!("c{i}"), "component": "ingest", "host": "10.0.0.1", "port": 80 + i })).collect();
        assert!(with(vec![nc(json!(nine))]).is_err());
        assert!(super::super::service::host_ok("::1") && super::super::service::host_ok("2001:db8::5"));
        let mut hr = m.clone();
        hr.capabilities = vec![nc(json!([]))];
        assert!(hr.is_high_risk());
    }

    #[test]
    fn rejects_bad_compat_versions() {
        let mut m = base();
        m.compat.min_server_version = Some("latest".into());
        assert!(m.validate().is_err());
        m.compat.min_server_version = Some("0.1.5-rc.3".into());
        m.validate().unwrap();
        m.compat.host_api = Some("2".into());
        assert!(m.validate().is_err());
    }
}
