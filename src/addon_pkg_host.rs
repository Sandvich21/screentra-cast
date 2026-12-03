//! Server-side glue for the v2 add-on package system: where the store, the
//! trust directory and the seed bundle live, and the start-up seeding hook.
//!
//! Nothing here runs unless an administrator uses the `/api/addons/_v2/*`
//! routes or enables `SCREENTRA_CAST_ADDON_SEED`.  With both unused, no file or
//! directory is created or read beyond the existing v1 behaviour.

use crate::addon_pkg::seed::{seed, SeedConfig};
use crate::addon_pkg::store::PackageStore;
use crate::addon_pkg::trust::TrustStore;
use crate::addon_pkg::{AuditEvent, PkgResult};
use crate::api::RuntimeState;
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};

pub const ENV_TRUST_DIR: &str = "SCREENTRA_CAST_ADDON_TRUST_DIR";
const DEFAULT_TRUST_DIR: &str = "/etc/screentra-cast/addon-trust.d";

pub(crate) fn store() -> PackageStore {
    PackageStore::new(crate::addons::data_dir().join("addons-v2"))
}

pub(crate) fn trust_dir() -> PathBuf {
    std::env::var(ENV_TRUST_DIR)
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(DEFAULT_TRUST_DIR))
}

/// Trust keys from `trust.json`, the migrated v1 global key and the signed
/// revocation list.  Fails closed on a malformed or unsigned revocation list.
pub(crate) fn load_trust(now: DateTime<Utc>) -> PkgResult<TrustStore> {
    TrustStore::load_with_builtin(&trust_dir(), Some(&crate::addons::addon_signing_public_key()), builtin_trust_keys(), now)
}

/// The first-party add-on release key(s) compiled into this build (`addon-packages/first-party-trust.json`).
/// Release bundles seed `screentra.*` packages signed with it; test keys only ever live in a test instance's
/// `trust.json`.
pub(crate) const BUILTIN_TRUST_JSON: &str = include_str!("../addon-packages/first-party-trust.json");

pub(crate) fn builtin_trust_keys() -> &'static [crate::addon_pkg::trust::TrustedKey] {
    static KEYS: std::sync::OnceLock<Vec<crate::addon_pkg::trust::TrustedKey>> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| match parse_builtin_trust(BUILTIN_TRUST_JSON) {
        Ok(keys) => keys,
        Err(error) => {
            log::error!("built-in first-party trust keys are invalid ({error}); none loaded");
            Vec::new()
        }
    })
}

pub(crate) fn parse_builtin_trust(text: &str) -> Result<Vec<crate::addon_pkg::trust::TrustedKey>, String> {
    use crate::addon_pkg::trust::{Tier, TrustFile, TRUST_FORMAT};
    let file: TrustFile = serde_json::from_str(text).map_err(|e| format!("malformed: {e}"))?;
    if file.format != TRUST_FORMAT {
        return Err("unsupported format".into());
    }
    for key in &file.keys {
        if key.tier != Tier::FirstParty || key.legacy || key.allowed_id_prefixes != ["screentra"] {
            return Err(format!("key {} must be a first-party key scoped to 'screentra'", key.id));
        }
    }
    // Same validation as trust.json (id matches the public key, label, window, ...).
    TrustStore::from_keys(file.keys.clone()).map_err(|e| e.message.to_string())?;
    Ok(file.keys)
}

#[cfg(test)]
mod builtin_trust_tests {
    use super::*;
    use crate::addon_pkg::trust::Tier;

    #[test]
    fn the_release_key_is_a_valid_first_party_screentra_key() {
        let keys = parse_builtin_trust(BUILTIN_TRUST_JSON).expect("built-in trust parses");
        assert_eq!(keys.len(), 1, "exactly one first-party release key");
        let key = &keys[0];
        assert_eq!(key.tier, Tier::FirstParty);
        assert_eq!(key.allowed_id_prefixes, vec!["screentra".to_string()]);
        assert_eq!(key.id, crate::addon_pkg::crypto::key_id(&key.public_key_bytes().unwrap()));
        assert!(!key.label.to_ascii_lowercase().contains("test"), "a test key must never be built in");
    }

    #[test]
    fn built_in_keys_merge_with_trust_json_and_trust_json_wins() {
        let dir = crate::addon_pkg::testkit::temp_dir("builtin-trust");
        let now = Utc::now();
        let builtin = parse_builtin_trust(BUILTIN_TRUST_JSON).unwrap();
        let store = TrustStore::load_with_builtin(&dir, None, &builtin, now).unwrap();
        assert!(store.key(&builtin[0].id).is_some(), "empty trust dir still trusts the release key");
        // An administrator's entry with the same id (e.g. with an expiry) replaces the built-in one.
        let mut mine = builtin[0].clone();
        mine.label = "pinned by the administrator".into();
        let file = crate::addon_pkg::trust::TrustFile { format: crate::addon_pkg::trust::TRUST_FORMAT.into(), keys: vec![mine] };
        std::fs::write(dir.join(crate::addon_pkg::trust::TRUST_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
        let store = TrustStore::load_with_builtin(&dir, None, &builtin, now).unwrap();
        assert_eq!(store.key(&builtin[0].id).unwrap().label, "pinned by the administrator");
        // A non-first-party or wrongly scoped built-in is refused.
        let bad = BUILTIN_TRUST_JSON.replace("\"first_party\"", "\"local\"");
        assert!(parse_builtin_trust(&bad).is_err());
    }
}

pub(crate) fn seed_config() -> SeedConfig {
    SeedConfig::from_env(Path::new(&crate::version::install_dir_for_static()).join("addon-seed"))
}

pub(crate) async fn record_events(state: &RuntimeState, actor: &str, events: &[AuditEvent]) {
    for event in events {
        if let Err(error) = state
            .client_repository()
            .record_audit_event(
                Some(actor),
                Some(actor),
                event.event_type,
                Some(&event.target),
                event.outcome,
                Some(&event.detail),
                &Utc::now().to_rfc3339(),
            )
            .await
        {
            log::error!("addon audit persistence failed for {}: {error}", event.event_type);
        }
    }
}

/// Seed bundled first-party packages (and apply the latest revocations).  Never
/// fatal: any problem is logged and start-up continues.
pub(crate) async fn startup(state: &RuntimeState) {
    let config = seed_config();
    if !config.enabled {
        return;
    }
    let now = Utc::now();
    let work = tokio::task::spawn_blocking(move || -> PkgResult<(usize, usize, Vec<AuditEvent>)> {
        let trust = load_trust(now)?;
        let store = store();
        let mut events = store.reconcile_revocations(&trust)?;
        let report = seed(&store, &trust, &config, crate::version::VERSION, now);
        events.extend(report.events);
        Ok((report.installed.len(), report.skipped.len(), events))
    })
    .await;
    match work {
        Ok(Ok((installed, skipped, events))) => {
            log::info!("addon seeding finished: installed={installed} skipped={skipped}");
            record_events(state, "system", &events).await;
        }
        Ok(Err(error)) => log::error!("addon seeding skipped: {error}"),
        Err(error) => log::error!("addon seeding task failed: {error}"),
    }
}
