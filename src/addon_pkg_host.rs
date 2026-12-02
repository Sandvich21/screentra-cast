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
    TrustStore::load(&trust_dir(), Some(&crate::addons::addon_signing_public_key()), now)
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
