//! Server-side display watchdog ingestion and player-config hints.
//!
//! Players may include an optional `"watchdog"` object on
//! `POST /api/clients/register`. Unknown or malformed entries are ignored so a
//! bad sample never rejects the heartbeat. `watchdog_static` is admin-controlled
//! and is never written from client reports.
//!
//! Player config advertises optional `dynamic` and `watchdog_static` booleans.
//! Frozen-screen checks on the client run only when `dynamic` is true and
//! `watchdog_static` is false.

use crate::models::{Layout, LayoutSetWithItems, Widget, WidgetType};

pub const HEALTH_OK: &str = "ok";
pub const HEALTH_BLANK: &str = "blank";
pub const HEALTH_FROZEN: &str = "frozen";
pub const HEALTH_SLEEPING: &str = "sleeping";

const MAX_REASON_CHARS: usize = 256;
const MAX_TIMESTAMP_CHARS: usize = 64;

/// One validated per-display watchdog sample ready to persist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchdogDisplayHealth {
    pub display_index: i64,
    pub health: String,
    pub health_since: Option<String>,
    pub last_recovery_at: Option<String>,
    pub reason: Option<String>,
}

/// Parse the optional register `"watchdog"` value.
///
/// A missing, non-object, or otherwise unusable payload yields an empty list.
/// Individual entries with an unknown health value, a missing display index, or
/// another malformed field are skipped.
pub fn parse_watchdog_report(value: Option<&serde_json::Value>) -> Vec<WatchdogDisplayHealth> {
    let Some(value) = value else {
        return Vec::new();
    };
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let Some(displays) = object.get("displays").and_then(|item| item.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in displays {
        if let Some(parsed) = parse_watchdog_display(entry) {
            out.push(parsed);
        }
    }
    out
}

fn parse_watchdog_display(entry: &serde_json::Value) -> Option<WatchdogDisplayHealth> {
    let object = entry.as_object()?;
    let display_index = object.get("display").and_then(json_display_index)?;
    if !(0..=63).contains(&display_index) {
        return None;
    }
    let health = object.get("health").and_then(|value| value.as_str())?;
    if !is_known_health(health) {
        return None;
    }
    Some(WatchdogDisplayHealth {
        display_index,
        health: health.to_string(),
        health_since: optional_timestamp(object.get("since")),
        last_recovery_at: optional_timestamp(object.get("last_recovery_at")),
        reason: optional_reason(object.get("reason")),
    })
}

fn json_display_index(value: &serde_json::Value) -> Option<i64> {
    if let Some(index) = value.as_i64() {
        return Some(index);
    }
    if let Some(index) = value.as_u64() {
        return i64::try_from(index).ok();
    }
    None
}

pub fn is_known_health(health: &str) -> bool {
    matches!(
        health,
        HEALTH_OK | HEALTH_BLANK | HEALTH_FROZEN | HEALTH_SLEEPING
    )
}

fn optional_timestamp(value: Option<&serde_json::Value>) -> Option<String> {
    let value = value?;
    if value.is_null() {
        return None;
    }
    let raw = value.as_str()?.trim();
    if raw.is_empty() || raw.len() > MAX_TIMESTAMP_CHARS {
        return None;
    }
    if raw.chars().any(|ch| ch.is_control()) {
        return None;
    }
    crate::content_expiry::parse_timestamp_utc(raw)
        .ok()
        .map(|_| raw.to_string())
}

fn optional_reason(value: Option<&serde_json::Value>) -> Option<String> {
    let raw = value?.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    let clipped: String = raw.chars().take(MAX_REASON_CHARS).collect();
    if clipped.chars().any(|ch| ch.is_control()) {
        return None;
    }
    Some(clipped)
}

/// True when frozen-screen checks should run for this display's current content.
///
/// A layout set with more than one active entry is treated as rotating content.
/// Otherwise the resolved layout and any remaining set member are inspected for
/// video, clocks/tickers, live embeds, and image/video playlists.
pub fn player_content_is_dynamic(
    layout: Option<&Layout>,
    layout_set: Option<&LayoutSetWithItems>,
    member_layouts: &[Layout],
) -> bool {
    if layout_set.is_some_and(|set| set.items.len() > 1) {
        return true;
    }
    if layout.is_some_and(layout_is_dynamic) {
        return true;
    }
    member_layouts.iter().any(layout_is_dynamic)
}

pub fn layout_is_dynamic(layout: &Layout) -> bool {
    layout.widgets.iter().any(widget_is_dynamic)
}

pub fn widget_is_dynamic(widget: &Widget) -> bool {
    match widget.widget_type {
        WidgetType::Video
        | WidgetType::Clock
        | WidgetType::Countdown
        | WidgetType::DateTime
        | WidgetType::News
        | WidgetType::Webpage
        | WidgetType::Calendar
        | WidgetType::Weather
        | WidgetType::Camera
        | WidgetType::Traffic
        | WidgetType::DataTableDisplay
        | WidgetType::CheckinLookup
        | WidgetType::FieldLookup => true,
        WidgetType::Image => playlist_len(&widget.props) > 1,
        _ => false,
    }
}

fn playlist_len(props: &serde_json::Value) -> usize {
    props
        .get("playlist")
        .and_then(|value| value.as_array())
        .map(|items| items.len())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::LayoutSetEntry;

    fn widget(widget_type: WidgetType, props: serde_json::Value) -> Widget {
        Widget {
            id: "w".into(),
            widget_type,
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 10.0,
            z: 0,
            props,
        }
    }

    fn layout_with(widgets: Vec<Widget>) -> Layout {
        Layout {
            id: "layout".into(),
            name: "Layout".into(),
            widgets,
            interactive: false,
            canvas_orientation: "landscape".into(),
            folder_id: None,
            page_type: "single".into(),
            timing_mode: "global".into(),
            duration: 15,
            shuffle: false,
            items: vec![],
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
            data_capture: None,
            interactive_theme: None,
            kind: "signage".into(),
            publish_at: None,
            expires_at: None,
        }
    }

    fn set_with(count: usize) -> LayoutSetWithItems {
        LayoutSetWithItems {
            id: "set".into(),
            name: "Set".into(),
            shuffle: false,
            dwell_secs: 15,
            items: (0..count)
                .map(|index| LayoutSetEntry {
                    id: format!("entry-{index}"),
                    layout_set_id: "set".into(),
                    layout_id: format!("layout-{index}"),
                    position: index as u32,
                    interval_secs: Some(15),
                    transition: None,
                    publish_at: None,
                    expires_at: None,
                })
                .collect(),
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    #[test]
    fn parse_watchdog_keeps_valid_entries_and_skips_malformed_ones() {
        let parsed = parse_watchdog_report(Some(&serde_json::json!({
            "displays": [
                {
                    "display": 0,
                    "health": "blank",
                    "since": "2026-12-27T06:00:00Z",
                    "last_recovery_at": "2026-12-27T06:03:00Z",
                    "reason": "near-uniform frame"
                },
                { "display": 1, "health": "sparkling" },
                { "display": "nope", "health": "ok" },
                { "health": "frozen" },
                { "display": 2, "health": "sleeping", "since": "not-a-time", "reason": "  " },
                "skip-me"
            ],
            "updated_at": "2026-12-27T06:03:00Z"
        })));
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].display_index, 0);
        assert_eq!(parsed[0].health, "blank");
        assert_eq!(parsed[0].health_since.as_deref(), Some("2026-12-27T06:00:00Z"));
        assert_eq!(
            parsed[0].last_recovery_at.as_deref(),
            Some("2026-12-27T06:03:00Z")
        );
        assert_eq!(parsed[0].reason.as_deref(), Some("near-uniform frame"));
        assert_eq!(parsed[1].display_index, 2);
        assert_eq!(parsed[1].health, "sleeping");
        assert!(parsed[1].health_since.is_none());
        assert!(parsed[1].reason.is_none());
    }

    #[test]
    fn parse_watchdog_ignores_missing_or_non_object_payloads() {
        assert!(parse_watchdog_report(None).is_empty());
        assert!(parse_watchdog_report(Some(&serde_json::json!("nope"))).is_empty());
        assert!(parse_watchdog_report(Some(&serde_json::json!({ "displays": "nope" }))).is_empty());
    }

    #[test]
    fn static_text_layout_is_not_dynamic() {
        let layout = layout_with(vec![widget(WidgetType::Text, serde_json::json!({"text": "Hi"}))]);
        assert!(!player_content_is_dynamic(Some(&layout), None, &[]));
        let image = layout_with(vec![widget(
            WidgetType::Image,
            serde_json::json!({"url": "/uploads/images/a.png"}),
        )]);
        assert!(!player_content_is_dynamic(Some(&image), None, &[]));
    }

    #[test]
    fn video_clock_playlist_and_multi_entry_sets_are_dynamic() {
        let video = layout_with(vec![widget(WidgetType::Video, serde_json::json!({"url": "/v.mp4"}))]);
        assert!(player_content_is_dynamic(Some(&video), None, &[]));
        let clock = layout_with(vec![widget(WidgetType::Clock, serde_json::json!({}))]);
        assert!(player_content_is_dynamic(Some(&clock), None, &[]));
        let news = layout_with(vec![widget(WidgetType::News, serde_json::json!({}))]);
        assert!(player_content_is_dynamic(Some(&news), None, &[]));
        let playlist = layout_with(vec![widget(
            WidgetType::Image,
            serde_json::json!({"playlist": [{"url": "/a.png"}, {"url": "/b.png"}]}),
        )]);
        assert!(player_content_is_dynamic(Some(&playlist), None, &[]));
        let set = set_with(2);
        let static_layout = layout_with(vec![widget(WidgetType::Text, serde_json::json!({"text": "A"}))]);
        assert!(player_content_is_dynamic(Some(&static_layout), Some(&set), &[]));
        let single = set_with(1);
        assert!(!player_content_is_dynamic(Some(&static_layout), Some(&single), &[]));
        assert!(player_content_is_dynamic(
            Some(&static_layout),
            Some(&single),
            &[video]
        ));
    }
}
