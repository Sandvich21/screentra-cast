//! Secret slots.  Manifests name slots, never values.  Values live per add-on at
//! `<data>/addon-secrets/<id>/<slot>` (mode 0600) and are read only by the host
//! when it injects them into a mediated fetch; a widget never sees one.
//! (Writing values is an admin-UI concern deferred past 2a.)

use crate::addon_pkg::channels::is_ident;
use crate::addon_pkg::manifest::validate_id;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

const MAX_SECRET_BYTES: u64 = 4096;

pub trait SecretStore: Send + Sync {
    /// The value for `slot` of `addon_id`, or `None` (missing, unreadable or unsafe).
    fn get(&self, addon_id: &str, slot: &str) -> Option<String>;
}

#[derive(Default)]
pub struct MemorySecrets {
    values: Mutex<HashMap<(String, String), String>>,
}

impl MemorySecrets {
    pub fn set(&self, addon_id: &str, slot: &str, value: &str) {
        self.values
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((addon_id.to_string(), slot.to_string()), value.to_string());
    }
}

impl SecretStore for MemorySecrets {
    fn get(&self, addon_id: &str, slot: &str) -> Option<String> {
        self.values.lock().unwrap_or_else(|e| e.into_inner()).get(&(addon_id.to_string(), slot.to_string())).cloned()
    }
}

pub struct FileSecrets {
    root: PathBuf,
}

impl FileSecrets {
    pub fn new(root: PathBuf) -> FileSecrets {
        FileSecrets { root }
    }
}

impl SecretStore for FileSecrets {
    fn get(&self, addon_id: &str, slot: &str) -> Option<String> {
        // The namespace is bound to the add-on id: another add-on's slot can never be named.
        validate_id(addon_id).ok()?;
        if !is_ident(slot, 32) {
            return None;
        }
        let path = self.root.join(addon_id).join(slot);
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_SECRET_BYTES {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return None; // readable by group/other: refuse rather than use it
            }
        }
        let text = std::fs::read_to_string(&path).ok()?;
        let value = text.trim_end_matches(['\n', '\r']).to_string();
        if value.is_empty() || value.chars().any(|c| c.is_control()) {
            return None;
        }
        Some(value)
    }
}

/// Phase 4 compatibility (two releases: 0.1.10 and 0.1.11): the traffic feature used to read its keys from
/// the server's environment.  Now that traffic is the `screentra.traffic` add-on, those variables still answer
/// for its secret slots when the slot has no stored value, so an existing install keeps working unchanged.
/// A stored value (`<data>/addon-secrets/screentra.traffic/<slot>`) always wins.
pub struct LegacyEnvSecrets<S> {
    inner: S,
}

pub const TRAFFIC_ADDON_ID: &str = "screentra.traffic";

impl<S: SecretStore> LegacyEnvSecrets<S> {
    pub fn new(inner: S) -> LegacyEnvSecrets<S> {
        LegacyEnvSecrets { inner }
    }
}

/// The legacy environment value for a traffic slot, with the core's own "is it configured" rules.
pub fn legacy_traffic_secret(slot: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let set = |name: &str| env(name).filter(|v| !v.is_empty());
    match slot {
        // `TrafficProvider::from_credentials`: both non-empty; sent as HTTP basic `user:password`.
        "penndot_rcrs" => Some(format!("{}:{}", set("PENNDOT_RCRS_USERNAME")?, set("PENNDOT_RCRS_PASSWORD")?)),
        // The core required a non-blank key and sent it as given.
        "ny511_api_key" => env("TRAFFIC_511NY_API_KEY").filter(|v| !v.trim().is_empty()),
        // The core trimmed the Static Maps key.
        "google_maps_static_api_key" => env("GOOGLE_MAPS_STATIC_API_KEY").map(|v| v.trim().to_string()).filter(|v| !v.is_empty()),
        _ => None,
    }
    .filter(|v| !v.chars().any(|c| c.is_control()))
}

impl<S: SecretStore> SecretStore for LegacyEnvSecrets<S> {
    fn get(&self, addon_id: &str, slot: &str) -> Option<String> {
        self.inner.get(addon_id, slot).or_else(|| {
            if addon_id != TRAFFIC_ADDON_ID {
                return None;
            }
            legacy_traffic_secret(slot, &|name| std::env::var(name).ok())
        })
    }
}

#[cfg(test)]
mod legacy_tests {
    use super::*;

    #[test]
    fn traffic_slots_fall_back_to_the_old_environment_variables_with_the_old_rules() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string());
        let both = env(&[("PENNDOT_RCRS_USERNAME", "u"), ("PENNDOT_RCRS_PASSWORD", "p")]);
        assert_eq!(legacy_traffic_secret("penndot_rcrs", &both).as_deref(), Some("u:p"));
        assert_eq!(legacy_traffic_secret("penndot_rcrs", &env(&[("PENNDOT_RCRS_USERNAME", "u")])), None);
        assert_eq!(legacy_traffic_secret("penndot_rcrs", &env(&[("PENNDOT_RCRS_USERNAME", "u"), ("PENNDOT_RCRS_PASSWORD", "")])), None);
        assert_eq!(legacy_traffic_secret("ny511_api_key", &env(&[("TRAFFIC_511NY_API_KEY", "   ")])), None);
        assert_eq!(legacy_traffic_secret("ny511_api_key", &env(&[("TRAFFIC_511NY_API_KEY", "k1")])).as_deref(), Some("k1"));
        assert_eq!(legacy_traffic_secret("google_maps_static_api_key", &env(&[("GOOGLE_MAPS_STATIC_API_KEY", " g ")])).as_deref(), Some("g"));
        assert_eq!(legacy_traffic_secret("other", &both), None);
        // A stored value wins, and only the traffic add-on gets the fallback.
        let mem = MemorySecrets::default();
        mem.set(TRAFFIC_ADDON_ID, "ny511_api_key", "stored");
        let s = LegacyEnvSecrets::new(mem);
        assert_eq!(s.get(TRAFFIC_ADDON_ID, "ny511_api_key").as_deref(), Some("stored"));
        assert_eq!(s.get("acme.widget", "penndot_rcrs"), None);
    }
}
