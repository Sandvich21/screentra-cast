//! Hall pass: first-party add-on `screentra.hall-pass` (seeded **disabled**).
//!
//! Non-emergency student hallway traffic only. The package is the switch; the
//! dashboard, templates, rendering, and APIs live in the core. While the
//! package is not active nothing here is exposed in the UI and `/api/hall-pass`
//! routes other than status answer 404.

pub mod api;
pub mod render;
pub mod store;
#[cfg(test)]
mod tests;
pub mod writer;

use chrono::{DateTime, Duration, Utc};
use std::sync::Mutex;
use std::time::Instant;

pub const ADDON_ID: &str = "screentra.hall-pass";
const CACHE_FOR: std::time::Duration = std::time::Duration::from_secs(2);

pub const IDENTIFIER_FIRST_LAST_INITIAL: &str = "first_last_initial";
pub const IDENTIFIER_INITIALS: &str = "initials";
pub const IDENTIFIER_PASS_ID: &str = "pass_id";
pub const IDENTIFIER_FULL_NAME: &str = "full_name";

pub const STATUS_ISSUED: &str = "issued";
pub const STATUS_AT_DESTINATION: &str = "at_destination";
pub const STATUS_RETURNED: &str = "returned";
pub const STATUS_EXPIRED: &str = "expired";
pub const STATUS_CANCELLED: &str = "cancelled";

static ACTIVE_CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    static TEST_ACTIVE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub fn force_active_for_test(value: Option<bool>) {
    TEST_ACTIVE.with(|c| c.set(value));
}

/// The `screentra.hall-pass` package is installed, enabled, granted and not revoked.
pub fn addon_active() -> bool {
    #[cfg(test)]
    {
        return TEST_ACTIVE.with(|c| c.get()).unwrap_or(false);
    }
    #[allow(unreachable_code)]
    {
        if let Ok(guard) = ACTIVE_CACHE.lock() {
            if let Some((at, value)) = *guard {
                if at.elapsed() < CACHE_FOR {
                    return value;
                }
            }
        }
        let value = read_active();
        if let Ok(mut guard) = ACTIVE_CACHE.lock() {
            *guard = Some((Instant::now(), value));
        }
        value
    }
}

fn read_active() -> bool {
    match crate::addon_pkg_host::store().state(ADDON_ID) {
        Ok(Some(state)) => state.is_active(),
        Ok(None) => false,
        Err(error) => {
            log::warn!("hall-pass package state unreadable, treating as off: {error}");
            false
        }
    }
}

pub fn invalidate() {
    if let Ok(mut guard) = ACTIVE_CACHE.lock() {
        *guard = None;
    }
}

pub fn identifier_modes() -> &'static [&'static str] {
    &[
        IDENTIFIER_FIRST_LAST_INITIAL,
        IDENTIFIER_INITIALS,
        IDENTIFIER_PASS_ID,
        IDENTIFIER_FULL_NAME,
    ]
}

pub fn normalize_identifier_mode(mode: &str) -> &'static str {
    match mode {
        IDENTIFIER_INITIALS => IDENTIFIER_INITIALS,
        IDENTIFIER_PASS_ID => IDENTIFIER_PASS_ID,
        IDENTIFIER_FULL_NAME => IDENTIFIER_FULL_NAME,
        _ => IDENTIFIER_FIRST_LAST_INITIAL,
    }
}

/// Format the student identifier that may appear on a rendered badge.
/// Never includes medical, counseling, or other sensitive notes.
pub fn format_identifier(full_name: &str, mode: &str, pass_code: &str) -> String {
    let cleaned = sanitize_display_name(full_name);
    match normalize_identifier_mode(mode) {
        IDENTIFIER_PASS_ID => pass_code.to_string(),
        IDENTIFIER_FULL_NAME => cleaned,
        IDENTIFIER_INITIALS => initials_of(&cleaned),
        _ => first_last_initial(&cleaned),
    }
}

pub fn sanitize_display_name(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn first_last_initial(name: &str) -> String {
    let parts: Vec<&str> = name.split_whitespace().collect();
    match parts.as_slice() {
        [] => String::new(),
        [first] => (*first).to_string(),
        [first, rest @ ..] => {
            let last = rest.last().copied().unwrap_or("");
            let initial = last
                .chars()
                .next()
                .map(|c| c.to_ascii_uppercase())
                .unwrap_or('?');
            format!("{first} {initial}.")
        }
    }
}

fn initials_of(name: &str) -> String {
    let parts: Vec<&str> = name.split_whitespace().collect();
    if parts.is_empty() {
        return String::new();
    }
    parts
        .iter()
        .filter_map(|p| p.chars().next())
        .map(|c| format!("{}.", c.to_ascii_uppercase()))
        .collect::<Vec<_>>()
        .join("")
}

pub fn parse_rfc3339(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

pub fn expected_return_at(issued_at: DateTime<Utc>, expected_minutes: i64) -> DateTime<Utc> {
    issued_at + Duration::minutes(expected_minutes.max(1))
}

/// Soft overdue: elapsed time exceeds the destination expected duration.
/// Does not lock the pass; staff can still return or cancel it.
pub fn is_overdue(
    status: &str,
    issued_at: &str,
    expected_minutes: i64,
    now: DateTime<Utc>,
) -> bool {
    if !matches!(
        status,
        STATUS_ISSUED | STATUS_AT_DESTINATION | STATUS_EXPIRED
    ) {
        return false;
    }
    let Some(issued) = parse_rfc3339(issued_at) else {
        return false;
    };
    now > expected_return_at(issued, expected_minutes)
}

pub fn display_status(status: &str, overdue: bool) -> &str {
    if overdue
        && matches!(
            status,
            STATUS_ISSUED | STATUS_AT_DESTINATION | STATUS_EXPIRED
        )
    {
        STATUS_EXPIRED
    } else {
        status
    }
}

pub fn is_active_status(status: &str) -> bool {
    matches!(
        status,
        STATUS_ISSUED | STATUS_AT_DESTINATION | STATUS_EXPIRED
    )
}

pub fn capacity_full(active: i64, cap: i64) -> bool {
    cap > 0 && active >= cap
}

#[derive(Clone, Debug)]
pub struct DisplayPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub width: u32,
    pub height: u32,
    pub color_mode: &'static str,
}

pub fn display_presets() -> &'static [DisplayPreset] {
    &[
        DisplayPreset {
            id: "santek_se0420c1",
            label: "Santek EZ Sign 4.2\" B/W (SE0420C1)",
            width: 400,
            height: 300,
            color_mode: "bw",
        },
        DisplayPreset {
            id: "epaper_2in9_bw",
            label: "2.9\" B/W (296 × 128)",
            width: 296,
            height: 128,
            color_mode: "bw",
        },
        DisplayPreset {
            id: "epaper_4in2_bwr",
            label: "4.2\" B/W/Red (400 × 300)",
            width: 400,
            height: 300,
            color_mode: "bwr",
        },
        DisplayPreset {
            id: "custom",
            label: "Custom width × height",
            width: 400,
            height: 300,
            color_mode: "bw",
        },
    ]
}

pub fn preset_by_id(id: &str) -> Option<&'static DisplayPreset> {
    display_presets().iter().find(|p| p.id == id)
}

pub fn packed_1bpp_len(width: u32, height: u32) -> usize {
    (((width as usize) + 7) / 8) * (height as usize)
}

pub fn maps_dir() -> std::path::PathBuf {
    crate::addons::data_dir().join("hall-pass").join("maps")
}
