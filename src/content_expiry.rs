//! Publish/expiry windows for layouts and layout-set entries.
//!
//! Timestamps are ISO-8601 / RFC 3339 values normalized to UTC. A window is
//! inactive when `publish_at` is still in the future or `expires_at` is now or
//! in the past. Player config uses these helpers to hide inactive content,
//! fall back to a scheduled or default layout, and advertise `next_change_at`.

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use std::collections::HashSet;

use crate::models::{Layout, LayoutSetEntry, LayoutSetWithItems};

/// Parse an ISO-8601 / RFC 3339 timestamp and normalize it to UTC.
pub fn parse_timestamp_utc(raw: &str) -> Result<DateTime<Utc>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("timestamp is empty".to_string());
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(parsed.with_timezone(&Utc));
    }
    // Accept a trailing Z already handled above; also accept offsets without a colon.
    if let Ok(parsed) = DateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%z") {
        return Ok(parsed.with_timezone(&Utc));
    }
    if let Ok(parsed) = DateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%.f%z") {
        return Ok(parsed.with_timezone(&Utc));
    }
    // Naive local-looking values from datetime-local are treated as UTC only
    // when they already include seconds; the admin UI always sends RFC 3339.
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S") {
        return Ok(Utc.from_utc_datetime(&naive));
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M") {
        return Ok(Utc.from_utc_datetime(&naive));
    }
    Err(format!("invalid timestamp '{trimmed}'"))
}

/// Normalize an optional timestamp. `None`, empty, and whitespace clear the value.
pub fn normalize_optional_timestamp(value: Option<&str>) -> Result<Option<String>, String> {
    match value {
        None => Ok(None),
        Some(raw) if raw.trim().is_empty() => Ok(None),
        Some(raw) => {
            let parsed = parse_timestamp_utc(raw)?;
            Ok(Some(parsed.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)))
        }
    }
}

pub fn validate_window(
    publish_at: &Option<String>,
    expires_at: &Option<String>,
) -> Result<(), String> {
    if let (Some(publish), Some(expires)) = (publish_at.as_deref(), expires_at.as_deref()) {
        let publish = parse_timestamp_utc(publish)?;
        let expires = parse_timestamp_utc(expires)?;
        if expires <= publish {
            return Err("expires_at must be after publish_at".to_string());
        }
    }
    Ok(())
}

pub fn normalize_window(
    publish_at: Option<&str>,
    expires_at: Option<&str>,
) -> Result<(Option<String>, Option<String>), String> {
    let publish_at = normalize_optional_timestamp(publish_at)?;
    let expires_at = normalize_optional_timestamp(expires_at)?;
    validate_window(&publish_at, &expires_at)?;
    Ok((publish_at, expires_at))
}

fn parsed_bound(value: Option<&str>) -> Option<DateTime<Utc>> {
    value.and_then(|raw| parse_timestamp_utc(raw).ok())
}

/// True when `now` is inside the optional publish/expiry window.
/// Unparseable stored values are treated as unset so a bad row cannot blank a display.
pub fn window_is_active(
    publish_at: Option<&str>,
    expires_at: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    if let Some(publish) = parsed_bound(publish_at) {
        if publish > now {
            return false;
        }
    }
    if let Some(expires) = parsed_bound(expires_at) {
        if expires <= now {
            return false;
        }
    }
    true
}

pub fn layout_is_active(layout: &Layout, now: DateTime<Utc>) -> bool {
    window_is_active(layout.publish_at.as_deref(), layout.expires_at.as_deref(), now)
}

pub fn entry_window_is_active(entry: &LayoutSetEntry, now: DateTime<Utc>) -> bool {
    window_is_active(entry.publish_at.as_deref(), entry.expires_at.as_deref(), now)
}

/// Earliest upcoming publish or expiry strictly after `now`.
pub fn upcoming_change(
    publish_at: Option<&str>,
    expires_at: Option<&str>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let mut next: Option<DateTime<Utc>> = None;
    for bound in [parsed_bound(publish_at), parsed_bound(expires_at)]
        .into_iter()
        .flatten()
    {
        if bound > now {
            next = Some(match next {
                Some(current) if current <= bound => current,
                _ => bound,
            });
        }
    }
    next
}

pub fn earliest_change(candidates: impl IntoIterator<Item = DateTime<Utc>>) -> Option<DateTime<Utc>> {
    candidates.into_iter().min()
}

pub fn format_utc(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Keep set entries whose own window and referenced layout are both active.
pub fn filter_active_set_entries(
    set: &LayoutSetWithItems,
    layout_active: impl Fn(&str) -> bool,
    now: DateTime<Utc>,
) -> LayoutSetWithItems {
    let mut filtered = set.clone();
    filtered.items.retain(|entry| {
        entry_window_is_active(entry, now) && layout_active(&entry.layout_id)
    });
    filtered
}

/// Collect upcoming publish/expiry instants from a layout and optional set.
pub fn collect_next_changes(
    layouts: &[&Layout],
    set: Option<&LayoutSetWithItems>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let mut times = Vec::new();
    for layout in layouts {
        if let Some(next) = upcoming_change(
            layout.publish_at.as_deref(),
            layout.expires_at.as_deref(),
            now,
        ) {
            times.push(next);
        }
    }
    if let Some(set) = set {
        for entry in &set.items {
            if let Some(next) = upcoming_change(
                entry.publish_at.as_deref(),
                entry.expires_at.as_deref(),
                now,
            ) {
                times.push(next);
            }
        }
    }
    earliest_change(times)
}

/// Walk candidate layout ids in order and return the first active one.
/// `visited` prevents loops when a fallback points at an already-tried layout.
pub fn first_active_layout_id(
    candidates: &[Option<String>],
    is_active: impl Fn(&str) -> bool,
) -> Option<String> {
    let mut visited = HashSet::new();
    for candidate in candidates {
        let Some(id) = candidate.as_deref().map(str::trim).filter(|id| !id.is_empty()) else {
            continue;
        };
        if !visited.insert(id.to_string()) {
            continue;
        }
        if is_active(id) {
            return Some(id.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn ts(value: &str) -> DateTime<Utc> {
        parse_timestamp_utc(value).unwrap()
    }

    #[test]
    fn rfc3339_offsets_normalize_to_utc() {
        let (publish, expires) = normalize_window(
            Some("2026-12-27T08:00:00-05:00"),
            Some("2026-12-28T01:00:00+00:00"),
        )
        .unwrap();
        assert_eq!(publish.as_deref(), Some("2026-12-27T13:00:00Z"));
        assert_eq!(expires.as_deref(), Some("2026-12-28T01:00:00Z"));
    }

    #[test]
    fn empty_and_null_clear_timestamps() {
        assert_eq!(normalize_optional_timestamp(None).unwrap(), None);
        assert_eq!(normalize_optional_timestamp(Some("")).unwrap(), None);
        assert_eq!(normalize_optional_timestamp(Some("   ")).unwrap(), None);
    }

    #[test]
    fn invalid_timestamps_and_inverted_windows_are_rejected() {
        assert!(normalize_optional_timestamp(Some("tomorrow")).is_err());
        assert!(normalize_window(
            Some("2026-12-28T00:00:00Z"),
            Some("2026-12-27T00:00:00Z"),
        )
        .is_err());
        assert!(normalize_window(
            Some("2026-12-27T00:00:00Z"),
            Some("2026-12-27T00:00:00Z"),
        )
        .is_err());
    }

    #[test]
    fn windows_hide_future_and_expired_content() {
        let now = ts("2026-12-27T12:00:00Z");
        assert!(!window_is_active(Some("2026-12-27T13:00:00Z"), None, now));
        assert!(!window_is_active(None, Some("2026-12-27T12:00:00Z"), now));
        assert!(window_is_active(
            Some("2026-12-27T11:00:00Z"),
            Some("2026-12-27T13:00:00Z"),
            now
        ));
    }

    #[test]
    fn next_change_is_the_earliest_future_bound() {
        let now = ts("2026-12-27T12:00:00Z");
        assert_eq!(
            upcoming_change(
                Some("2026-12-27T11:00:00Z"),
                Some("2026-12-27T15:00:00Z"),
                now
            ),
            Some(ts("2026-12-27T15:00:00Z"))
        );
        assert_eq!(
            upcoming_change(Some("2026-12-27T13:00:00Z"), Some("2026-12-27T18:00:00Z"), now),
            Some(ts("2026-12-27T13:00:00Z"))
        );
        assert_eq!(
            earliest_change([ts("2026-12-27T18:00:00Z"), ts("2026-12-27T14:00:00Z")]),
            Some(ts("2026-12-27T14:00:00Z"))
        );
    }

    #[test]
    fn fallback_skips_inactive_and_repeated_ids() {
        let chosen = first_active_layout_id(
            &[
                Some("expired".into()),
                Some("expired".into()),
                Some("scheduled".into()),
                Some("default".into()),
            ],
            |id| id != "expired",
        );
        assert_eq!(chosen.as_deref(), Some("scheduled"));
        let none = first_active_layout_id(
            &[Some("expired".into()), Some("also-expired".into())],
            |_| false,
        );
        assert_eq!(none, None);
    }

    #[test]
    fn set_entries_drop_inactive_windows_and_layouts() {
        let now = Utc.with_ymd_and_hms(2026, 12, 27, 12, 0, 0).unwrap();
        let set = LayoutSetWithItems {
            id: "set".into(),
            name: "Set".into(),
            shuffle: false,
            dwell_secs: 15,
            items: vec![
                LayoutSetEntry {
                    id: "a".into(),
                    layout_set_id: "set".into(),
                    layout_id: "live".into(),
                    position: 0,
                    interval_secs: Some(15),
                    transition: None,
                    publish_at: None,
                    expires_at: None,
                },
                LayoutSetEntry {
                    id: "b".into(),
                    layout_set_id: "set".into(),
                    layout_id: "future".into(),
                    position: 1,
                    interval_secs: Some(15),
                    transition: None,
                    publish_at: Some("2026-12-28T00:00:00Z".into()),
                    expires_at: None,
                },
                LayoutSetEntry {
                    id: "c".into(),
                    layout_set_id: "set".into(),
                    layout_id: "gone".into(),
                    position: 2,
                    interval_secs: Some(15),
                    transition: None,
                    publish_at: None,
                    expires_at: Some("2026-12-27T11:00:00Z".into()),
                },
                LayoutSetEntry {
                    id: "d".into(),
                    layout_set_id: "set".into(),
                    layout_id: "expired-layout".into(),
                    position: 3,
                    interval_secs: Some(15),
                    transition: None,
                    publish_at: None,
                    expires_at: None,
                },
            ],
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
        };
        let filtered = filter_active_set_entries(&set, |id| id == "live" || id == "future", now);
        assert_eq!(filtered.items.len(), 1);
        assert_eq!(filtered.items[0].layout_id, "live");
    }
}
