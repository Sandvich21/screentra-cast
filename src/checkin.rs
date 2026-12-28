//! Server-driven player check-in interval policy.
//!
//! Register and config responses include `next_checkin_seconds` so players can
//! follow a jittered interval chosen by the server. Policy knobs come from
//! environment variables and from `server_runtime_state` (via [`StateStore`]).
//! Read-only maintenance and an explicit backoff override multiply the base
//! interval. Online/stale client status thresholds stay at least 90s / 300s and
//! scale up when the effective interval rises above about 45 seconds.

use crate::state_store::StateStore;
use rand_core::{OsRng, RngCore};
use serde_json::Value;
use std::sync::{OnceLock, RwLock};

pub const DEFAULT_BASE_SECONDS: u64 = 30;
pub const DEFAULT_MIN_SECONDS: u64 = 5;
pub const DEFAULT_MAX_SECONDS: u64 = 3600;
pub const DEFAULT_BACKOFF_MULTIPLIER: f64 = 2.0;
pub const JITTER_FRACTION: f64 = 0.20;
pub const ONLINE_FLOOR_SECS: i64 = 90;
pub const STALE_FLOOR_SECS: i64 = 300;
pub const SCALE_AFTER_INTERVAL_SECS: u64 = 45;
pub const RUNTIME_STATE_KEY: &str = "checkin_policy";

pub const ENV_BASE_SECONDS: &str = "SIGNAGE_CHECKIN_BASE_SECONDS";
pub const ENV_MIN_SECONDS: &str = "SIGNAGE_CHECKIN_MIN_SECONDS";
pub const ENV_MAX_SECONDS: &str = "SIGNAGE_CHECKIN_MAX_SECONDS";
pub const ENV_BACKOFF_MULTIPLIER: &str = "SIGNAGE_CHECKIN_BACKOFF_MULTIPLIER";
pub const ENV_BACKOFF: &str = "SIGNAGE_CHECKIN_BACKOFF";

#[derive(Debug, Clone, PartialEq)]
pub struct CheckinPolicy {
    pub base_seconds: u64,
    pub min_seconds: u64,
    pub max_seconds: u64,
    pub backoff_multiplier: f64,
    pub backoff_override: bool,
}

impl Default for CheckinPolicy {
    fn default() -> Self {
        Self {
            base_seconds: DEFAULT_BASE_SECONDS,
            min_seconds: DEFAULT_MIN_SECONDS,
            max_seconds: DEFAULT_MAX_SECONDS,
            backoff_multiplier: DEFAULT_BACKOFF_MULTIPLIER,
            backoff_override: false,
        }
    }
}

impl CheckinPolicy {
    pub fn from_env() -> Self {
        let mut policy = Self::default();
        if let Some(value) = parse_u64_env(ENV_BASE_SECONDS) {
            policy.base_seconds = value;
        }
        if let Some(value) = parse_u64_env(ENV_MIN_SECONDS) {
            policy.min_seconds = value;
        }
        if let Some(value) = parse_u64_env(ENV_MAX_SECONDS) {
            policy.max_seconds = value;
        }
        if let Some(value) = parse_f64_env(ENV_BACKOFF_MULTIPLIER) {
            policy.backoff_multiplier = value;
        }
        if let Some(value) = parse_bool_env(ENV_BACKOFF) {
            policy.backoff_override = value;
        }
        policy.normalize();
        policy
    }

    pub fn overlay_runtime_json(&mut self, value: &Value) {
        let Some(object) = value.as_object() else {
            return;
        };
        if let Some(parsed) = json_u64(
            object
                .get("base_seconds")
                .or_else(|| object.get("base_interval")),
        ) {
            self.base_seconds = parsed;
        }
        if let Some(parsed) = json_u64(object.get("min_seconds").or_else(|| object.get("minimum")))
        {
            self.min_seconds = parsed;
        }
        if let Some(parsed) = json_u64(object.get("max_seconds").or_else(|| object.get("maximum")))
        {
            self.max_seconds = parsed;
        }
        if let Some(parsed) = json_f64(
            object
                .get("backoff_multiplier")
                .or_else(|| object.get("multiplier")),
        ) {
            self.backoff_multiplier = parsed;
        }
        if let Some(parsed) = json_bool(
            object
                .get("backoff")
                .or_else(|| object.get("backoff_override"))
                .or_else(|| object.get("load_backoff")),
        ) {
            self.backoff_override = parsed;
        }
        self.normalize();
    }

    fn normalize(&mut self) {
        if self.min_seconds == 0 {
            self.min_seconds = DEFAULT_MIN_SECONDS;
        }
        if self.max_seconds == 0 {
            self.max_seconds = DEFAULT_MAX_SECONDS;
        }
        if self.min_seconds > self.max_seconds {
            std::mem::swap(&mut self.min_seconds, &mut self.max_seconds);
        }
        if self.base_seconds == 0 {
            self.base_seconds = DEFAULT_BASE_SECONDS;
        }
        if !self.backoff_multiplier.is_finite() || self.backoff_multiplier < 1.0 {
            self.backoff_multiplier = DEFAULT_BACKOFF_MULTIPLIER;
        }
        self.base_seconds = clamp_u64(self.base_seconds, self.min_seconds, self.max_seconds);
    }

    pub fn backoff_active(&self) -> bool {
        self.backoff_override || crate::maintenance::is_read_only()
    }

    /// Unjittered interval after backoff and min/max clamping.
    pub fn effective_interval_seconds(&self) -> u64 {
        let mut interval = self.base_seconds as f64;
        if self.backoff_active() {
            interval *= self.backoff_multiplier;
        }
        let rounded = interval.round();
        let as_u64 = if rounded.is_finite() && rounded > 0.0 {
            rounded as u64
        } else {
            self.base_seconds
        };
        clamp_u64(as_u64, self.min_seconds, self.max_seconds)
    }

    pub fn next_checkin_seconds(&self) -> u64 {
        jittered_interval(
            self.effective_interval_seconds(),
            self.min_seconds,
            self.max_seconds,
        )
    }

    pub fn online_threshold_secs(&self) -> i64 {
        let effective = self.effective_interval_seconds();
        if effective > SCALE_AFTER_INTERVAL_SECS {
            ONLINE_FLOOR_SECS.max((effective as i64).saturating_mul(3))
        } else {
            ONLINE_FLOOR_SECS
        }
    }

    pub fn stale_threshold_secs(&self) -> i64 {
        let effective = self.effective_interval_seconds();
        let online = self.online_threshold_secs();
        let scaled = if effective > SCALE_AFTER_INTERVAL_SECS {
            STALE_FLOOR_SECS.max((effective as i64).saturating_mul(10))
        } else {
            STALE_FLOOR_SECS
        };
        scaled.max(online.saturating_add(1))
    }
}

fn cached_policy_lock() -> &'static RwLock<CheckinPolicy> {
    static CACHED: OnceLock<RwLock<CheckinPolicy>> = OnceLock::new();
    CACHED.get_or_init(|| RwLock::new(CheckinPolicy::from_env()))
}

pub fn cached_policy() -> CheckinPolicy {
    cached_policy_lock()
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

fn store_cached_policy(policy: CheckinPolicy) {
    let mut guard = cached_policy_lock()
        .write()
        .unwrap_or_else(|error| error.into_inner());
    *guard = policy;
}

/// Reload env knobs, overlay `server_runtime_state`, and cache the result.
pub async fn refresh_from_store(store: &StateStore) -> CheckinPolicy {
    let mut policy = CheckinPolicy::from_env();
    match store.get_runtime_state(RUNTIME_STATE_KEY).await {
        Ok(Some((value_json, _updated_at))) => match serde_json::from_str::<Value>(&value_json) {
            Ok(value) => policy.overlay_runtime_json(&value),
            Err(error) => {
                log::warn!(
                    "checkin_policy runtime state is malformed; using env/defaults: {error}"
                );
            }
        },
        Ok(None) => {}
        Err(error) => {
            log::warn!("failed to read checkin_policy runtime state: {error}");
        }
    }
    store_cached_policy(policy.clone());
    policy
}

pub fn effective_interval_seconds_cached() -> u64 {
    cached_policy().effective_interval_seconds()
}

pub fn online_threshold_secs() -> i64 {
    cached_policy().online_threshold_secs()
}

pub fn stale_threshold_secs() -> i64 {
    cached_policy().stale_threshold_secs()
}

#[cfg(test)]
pub fn jitter_bounds(base: u64, min_seconds: u64, max_seconds: u64) -> (u64, u64) {
    let span = ((base as f64) * JITTER_FRACTION).round() as u64;
    let low = base.saturating_sub(span);
    let high = base.saturating_add(span);
    (
        clamp_u64(low, min_seconds, max_seconds),
        clamp_u64(high, min_seconds, max_seconds),
    )
}

pub(crate) fn jittered_interval(base: u64, min_seconds: u64, max_seconds: u64) -> u64 {
    let span = (base as f64) * JITTER_FRACTION;
    let unit = random_signed_unit();
    let jittered = (base as f64 + unit * span).round();
    let as_u64 = if jittered.is_finite() && jittered > 0.0 {
        jittered as u64
    } else {
        base
    };
    clamp_u64(as_u64, min_seconds, max_seconds)
}

fn random_signed_unit() -> f64 {
    let mut bytes = [0u8; 8];
    OsRng.fill_bytes(&mut bytes);
    let sample = u64::from_le_bytes(bytes);
    // Map to [-1.0, 1.0].
    (sample as f64 / u64::MAX as f64) * 2.0 - 1.0
}

fn clamp_u64(value: u64, min_seconds: u64, max_seconds: u64) -> u64 {
    value.max(min_seconds).min(max_seconds)
}

fn parse_u64_env(name: &str) -> Option<u64> {
    let raw = std::env::var(name).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse::<u64>().ok().filter(|value| *value > 0)
}

fn parse_f64_env(name: &str) -> Option<f64> {
    let raw = std::env::var(name).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 1.0)
}

fn parse_bool_env(name: &str) -> Option<bool> {
    let raw = std::env::var(name).ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn json_u64(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    if let Some(number) = value.as_u64() {
        return (number > 0).then_some(number);
    }
    if let Some(number) = value.as_i64() {
        return (number > 0).then_some(number as u64);
    }
    if let Some(number) = value.as_f64() {
        if number.is_finite() && number > 0.0 {
            return Some(number.round() as u64);
        }
    }
    value
        .as_str()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .filter(|number| *number > 0)
}

fn json_f64(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    if let Some(number) = value.as_f64() {
        return (number.is_finite() && number >= 1.0).then_some(number);
    }
    value
        .as_str()
        .and_then(|text| text.trim().parse::<f64>().ok())
        .filter(|number| number.is_finite() && *number >= 1.0)
}

fn json_bool(value: Option<&Value>) -> Option<bool> {
    let value = value?;
    if let Some(flag) = value.as_bool() {
        return Some(flag);
    }
    match value.as_str()?.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
pub fn replace_cached_policy_for_test(policy: CheckinPolicy) {
    store_cached_policy(policy);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_keeps_classic_online_and_stale_floors() {
        let policy = CheckinPolicy::default();
        assert_eq!(policy.effective_interval_seconds(), 30);
        assert_eq!(policy.online_threshold_secs(), 90);
        assert_eq!(policy.stale_threshold_secs(), 300);
        let (low, high) = jitter_bounds(30, 5, 3600);
        assert_eq!((low, high), (24, 36));
    }

    #[test]
    fn jitter_stays_inside_twenty_percent_and_policy_clamps() {
        let policy = CheckinPolicy::default();
        let (low, high) = jitter_bounds(
            policy.effective_interval_seconds(),
            policy.min_seconds,
            policy.max_seconds,
        );
        for _ in 0..200 {
            let value = policy.next_checkin_seconds();
            assert!(
                (low..=high).contains(&value),
                "jittered interval {value} outside [{low}, {high}]"
            );
        }

        let mut tight = CheckinPolicy {
            base_seconds: 30,
            min_seconds: 28,
            max_seconds: 32,
            ..CheckinPolicy::default()
        };
        tight.normalize();
        for _ in 0..50 {
            let value = tight.next_checkin_seconds();
            assert!((28..=32).contains(&value));
        }
    }

    #[test]
    fn env_and_runtime_overrides_replace_defaults() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let previous = [
            ENV_BASE_SECONDS,
            ENV_MIN_SECONDS,
            ENV_MAX_SECONDS,
            ENV_BACKOFF_MULTIPLIER,
            ENV_BACKOFF,
        ]
        .map(|name| (name, std::env::var_os(name)));
        unsafe {
            std::env::set_var(ENV_BASE_SECONDS, "40");
            std::env::set_var(ENV_MIN_SECONDS, "10");
            std::env::set_var(ENV_MAX_SECONDS, "90");
            std::env::set_var(ENV_BACKOFF_MULTIPLIER, "1.5");
            std::env::set_var(ENV_BACKOFF, "0");
        }
        let mut policy = CheckinPolicy::from_env();
        assert_eq!(policy.base_seconds, 40);
        assert_eq!(policy.min_seconds, 10);
        assert_eq!(policy.max_seconds, 90);
        assert!((policy.backoff_multiplier - 1.5).abs() < f64::EPSILON);
        assert!(!policy.backoff_override);

        policy.overlay_runtime_json(&serde_json::json!({
            "base_seconds": 50,
            "min_seconds": 12,
            "max_seconds": 80,
            "backoff_multiplier": 3.0,
            "backoff": true
        }));
        assert_eq!(policy.base_seconds, 50);
        assert_eq!(policy.min_seconds, 12);
        assert_eq!(policy.max_seconds, 80);
        assert!((policy.backoff_multiplier - 3.0).abs() < f64::EPSILON);
        assert!(policy.backoff_override);
        assert_eq!(policy.effective_interval_seconds(), 80);

        for (name, value) in previous {
            unsafe {
                match value {
                    Some(old) => std::env::set_var(name, old),
                    None => std::env::remove_var(name),
                }
            }
        }
        replace_cached_policy_for_test(CheckinPolicy::from_env());
    }

    #[test]
    fn backoff_multiplier_and_threshold_scaling_follow_effective_interval() {
        let mut policy = CheckinPolicy {
            backoff_override: true,
            ..CheckinPolicy::default()
        };
        policy.normalize();
        assert_eq!(policy.effective_interval_seconds(), 60);
        assert_eq!(policy.online_threshold_secs(), 180);
        assert_eq!(policy.stale_threshold_secs(), 600);

        let raised = CheckinPolicy {
            base_seconds: 50,
            ..CheckinPolicy::default()
        };
        assert_eq!(raised.online_threshold_secs(), 150);
        assert_eq!(raised.stale_threshold_secs(), 500);

        let still_default = CheckinPolicy {
            base_seconds: 40,
            ..CheckinPolicy::default()
        };
        // 40s is below the ~45s scaling gate, so the historic floors remain.
        assert_eq!(still_default.online_threshold_secs(), 90);
        assert_eq!(still_default.stale_threshold_secs(), 300);
    }
}
