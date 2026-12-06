//! In-memory last-value store for cross-add-on channels (Phase 2b).
//!
//! A *publisher* add-on declares `events_publish` channels (with an explicit `allow` list of reader
//! add-on ids); a provider component of that add-on publishes to them through `host_publish`.  A
//! *reader* add-on declares a `host_api_read` channel naming the publisher and the channel.  The
//! gateway checks both sides (publisher active + granted + declares + allows the reader; reader
//! active + granted + declares) before it hands a value over.  The bus itself only stores values:
//! bounded count, bounded size per value, minimum interval per channel, and a value is bound to the
//! publisher's manifest digest so an updated publisher never serves its predecessor's data.

use super::RuntimeError;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const MAX_BUS_ENTRIES: usize = 128;

struct Entry {
    value: Value,
    digest: String,
    at: String,
    mono: Instant,
}

#[derive(Default)]
pub struct ChannelBus {
    entries: Mutex<HashMap<String, Entry>>,
}

fn key(publisher: &str, channel: &str) -> String {
    format!("{publisher}\u{1f}{channel}")
}

impl ChannelBus {
    #[allow(clippy::too_many_arguments)]
    pub fn publish(
        &self,
        publisher: &str,
        digest: &str,
        channel: &str,
        value: Value,
        max_bytes: usize,
        min_interval: Duration,
        at: String,
        mono: Instant,
    ) -> Result<(), RuntimeError> {
        let size = serde_json::to_vec(&value).map(|v| v.len()).unwrap_or(usize::MAX);
        if size > max_bytes {
            return Err(RuntimeError::new(413, "too_large", "published value exceeds the channel's max_bytes"));
        }
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let k = key(publisher, channel);
        if let Some(existing) = map.get(&k) {
            if existing.digest == digest && mono.saturating_duration_since(existing.mono) < min_interval {
                return Err(RuntimeError::new(429, "rate_limited", "this channel was published too recently"));
            }
        } else if map.len() >= MAX_BUS_ENTRIES {
            return Err(RuntimeError::new(507, "bus_full", "too many published channels"));
        }
        map.insert(k, Entry { value, digest: digest.to_string(), at, mono });
        Ok(())
    }

    /// The last value, only if it was published by the publisher's *current* package digest.
    pub fn read(&self, publisher: &str, digest: &str, channel: &str) -> Option<(Value, String)> {
        let map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&key(publisher, channel)).filter(|e| e.digest == digest).map(|e| (e.value.clone(), e.at.clone()))
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}
