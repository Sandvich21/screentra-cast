//! Small in-memory limiters with injectable clocks (tests pass their own `Instant`).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Fixed-window counter per key.
#[derive(Default)]
pub struct RateLimiter {
    windows: Mutex<HashMap<String, (Instant, u32)>>,
}

impl RateLimiter {
    /// Count one event; `false` when `max` events were already seen in `window`.
    pub fn allow(&self, key: &str, now: Instant, max: u32, window: Duration) -> bool {
        let mut map = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 4096 {
            map.retain(|_, (start, _)| now.saturating_duration_since(*start) < window);
        }
        let entry = map.entry(key.to_string()).or_insert((now, 0));
        if now.saturating_duration_since(entry.0) >= window {
            *entry = (now, 0);
        }
        if entry.1 >= max {
            return false;
        }
        entry.1 += 1;
        true
    }
}

/// At most one event per `interval` per key (used for upstream fetches).
#[derive(Default)]
pub struct MinInterval {
    last: Mutex<HashMap<String, Instant>>,
}

impl MinInterval {
    pub fn allow(&self, key: &str, now: Instant, interval: Duration) -> bool {
        let mut map = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 4096 {
            map.retain(|_, at| now.saturating_duration_since(*at) < Duration::from_secs(3600));
        }
        if let Some(at) = map.get(key) {
            if now.saturating_duration_since(*at) < interval {
                return false;
            }
        }
        map.insert(key.to_string(), now);
        true
    }
}

/// Bounded cache with per-entry insertion time and byte accounting.
pub struct TtlCache<V> {
    entries: Mutex<HashMap<String, (Instant, usize, V)>>,
    max_entries: usize,
    max_bytes: usize,
}

impl<V: Clone> TtlCache<V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        TtlCache { entries: Mutex::new(HashMap::new()), max_entries, max_bytes }
    }

    /// The value and its age, if present (the caller decides fresh vs stale).
    pub fn get(&self, key: &str, now: Instant) -> Option<(V, Duration)> {
        let map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.get(key).map(|(at, _, v)| (v.clone(), now.saturating_duration_since(*at)))
    }

    pub fn put(&self, key: &str, value: V, size: usize, now: Instant, max_age: Duration) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, (at, _, _)| now.saturating_duration_since(*at) <= max_age);
        let mut total: usize = map.values().map(|(_, s, _)| *s).sum();
        while (map.len() >= self.max_entries || total + size > self.max_bytes) && !map.is_empty() {
            let oldest = map.iter().min_by_key(|(_, (at, _, _))| *at).map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    if let Some((_, s, _)) = map.remove(&k) {
                        total = total.saturating_sub(s);
                    }
                }
                None => break,
            }
        }
        if size <= self.max_bytes {
            map.insert(key.to_string(), (now, size, value));
        }
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}
