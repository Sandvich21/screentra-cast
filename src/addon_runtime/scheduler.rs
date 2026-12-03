//! Periodic provider calls and the enforcement sweep (Phase 2c).
//!
//! A `widget_provide` channel may declare `schedule_s` (30 s – 24 h, no required parameters).  The scheduler
//! calls such a channel through the normal gateway path — so every check applies exactly as for a widget's
//! request: the add-on must be active, granted, *approved for providers*, rate-limited, and the provider
//! runs in the sandboxed helper — which lets a publisher keep its `events_publish` channels fresh while
//! nobody is looking at a widget.  There is one task for the whole server and at most [`MAX_PER_TICK`]
//! calls per tick; a failing provider is not retried faster than its period (and has the circuit breaker).

use super::gateway::Gateway;
use crate::addon_pkg::channels::ChannelDecl;
use crate::addon_pkg::store::APPROVAL_PROVIDERS;
use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const MAX_PER_TICK: usize = 8;
pub const TICK: Duration = Duration::from_secs(10);

#[derive(Debug, Default, PartialEq)]
pub struct TickReport {
    /// `addon/channel` pairs that were called.
    pub called: Vec<String>,
    /// `(addon/channel, error code)` of the calls that failed.
    pub failed: Vec<(String, &'static str)>,
}

#[derive(Default)]
pub struct Scheduler {
    last: Mutex<HashMap<String, Instant>>,
}

impl Scheduler {
    pub async fn tick(&self, gateway: &Gateway, now: DateTime<Utc>, mono: Instant) -> TickReport {
        let mut report = TickReport::default();
        if gateway.provider_host().is_none() {
            return report;
        }
        for id in gateway.loader().installed_ids() {
            let Ok(addon) = gateway.loader().load_active(&id, now) else { continue };
            if !addon.grant.has_approval(APPROVAL_PROVIDERS) {
                continue;
            }
            for decl in &addon.channels {
                let ChannelDecl::Provider(p) = decl else { continue };
                let Some(period) = p.schedule_s else { continue };
                if report.called.len() >= MAX_PER_TICK {
                    return report;
                }
                let key = format!("{}|{}|{}", addon.id, addon.record.manifest_sha256, p.name);
                {
                    let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
                    if last.len() > 1024 {
                        last.retain(|_, t| mono.saturating_duration_since(*t) < Duration::from_secs(86_400));
                    }
                    if last.get(&key).is_some_and(|t| mono.saturating_duration_since(*t) < Duration::from_secs(period)) {
                        continue;
                    }
                    last.insert(key, mono);
                }
                let label = format!("{}/{}", addon.id, p.name);
                report.called.push(label.clone());
                if let Err(e) = gateway.request(&addon.id, &p.name, &BTreeMap::new(), now, mono).await {
                    log::warn!("scheduled provider call {label} failed: {}", e.code);
                    report.failed.push((label, e.code));
                }
            }
        }
        report
    }
}
