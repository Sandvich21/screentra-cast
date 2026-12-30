//! Widget-type registry and generic add-on data-channel scaffold.
//!
//! Phase 0.4 of the add-on revamp.  This module introduces *extension points
//! only*; it changes no behavior.  Today every widget type is a variant of
//! [`WidgetType`] and persists as a fixed wire string.  The registry is the one
//! place that maps wire strings (including legacy aliases) to variants and
//! records which built-in widget types are slated to become first-party add-ons
//! (weather, traffic, camera).  Wire strings are never renamed.
//!
//! The data-channel table is the server-side counterpart of the player's
//! generic widget slot: an add-on will register named, read-only JSON
//! channels (for example a weather forecast) that its widgets can poll through
//! `GET /api/addons/{addon_id}/data/{channel}`.  No channel is registered yet, so
//! the endpoint answers 404 for everything.

use crate::models::WidgetType;

/// One built-in widget type.
#[allow(dead_code)]
pub struct WidgetTypeInfo {
    /// Persisted/wire string (what `serde` writes and the editor/player use).
    pub wire: &'static str,
    pub widget_type: WidgetType,
    /// First-party add-on that will own this widget type once it is extracted.
    /// `None` for widget types that stay in the core.
    pub first_party_addon: Option<&'static str>,
}

const fn core(wire: &'static str, widget_type: WidgetType) -> WidgetTypeInfo {
    WidgetTypeInfo { wire, widget_type, first_party_addon: None }
}

const fn addon(wire: &'static str, widget_type: WidgetType, addon: &'static str) -> WidgetTypeInfo {
    WidgetTypeInfo { wire, widget_type, first_party_addon: Some(addon) }
}

/// Every built-in widget type, in enum order.
pub static BUILTIN_WIDGET_TYPES: &[WidgetTypeInfo] = &[
    core("text", WidgetType::Text),
    core("image", WidgetType::Image),
    core("video", WidgetType::Video),
    core("clock", WidgetType::Clock),
    core("countdown", WidgetType::Countdown),
    core("webpage", WidgetType::Webpage),
    core("rectangle", WidgetType::Rectangle),
    core("datetime", WidgetType::DateTime),
    core("calendar", WidgetType::Calendar),
    addon("weather", WidgetType::Weather, "weather"),
    addon("camera", WidgetType::Camera, "camera"),
    addon("traffic", WidgetType::Traffic, "traffic"),
    core("music", WidgetType::Music),
    core("sound", WidgetType::Sound),
    core("news", WidgetType::News),
    core("button", WidgetType::Button),
    core("dropdown", WidgetType::Dropdown),
    core("checkbox", WidgetType::Checkbox),
    core("checkbox-list", WidgetType::CheckboxList),
    core("radio", WidgetType::Radio),
    core("textbox", WidgetType::Textbox),
    core("keyboard", WidgetType::Keyboard),
    core("directory-person", WidgetType::DirectoryPerson),
    core("checkin-lookup", WidgetType::CheckinLookup),
    core("field-lookup", WidgetType::FieldLookup),
    core("scanner-input", WidgetType::ScannerInput),
    core("data-table-display", WidgetType::DataTableDisplay),
    core("line", WidgetType::Line),
    core("qr", WidgetType::Qr),
    core("barcode", WidgetType::Barcode),
    core("code", WidgetType::Code),
];

/// Legacy spellings accepted when reading stored widget types, as
/// `(alias, canonical wire string)`.
pub static WIDGET_TYPE_ALIASES: &[(&str, &str)] = &[
    // serde used to write the variant without its hyphen.
    ("checkboxlist", "checkbox-list"),
];

/// Resolve an alias to its canonical wire string; other strings are returned unchanged.
#[allow(dead_code)]
pub fn canonical_wire(wire: &str) -> &str {
    WIDGET_TYPE_ALIASES
        .iter()
        .find(|(alias, _)| *alias == wire)
        .map(|(_, canonical)| *canonical)
        .unwrap_or(wire)
}

/// Look up a built-in widget type by wire string or alias.
pub fn resolve(wire: &str) -> Option<&'static WidgetTypeInfo> {
    let canonical = canonical_wire(wire);
    BUILTIN_WIDGET_TYPES.iter().find(|info| info.wire == canonical)
}

/// Map a stored widget-type string to its variant.  Unknown strings fall back
/// to `Text`, exactly as the old hand-written match in the removed SQLite layer did.
pub fn widget_type_from_wire(wire: &str) -> WidgetType {
    resolve(wire)
        .map(|info| info.widget_type.clone())
        .unwrap_or(WidgetType::Text)
}

/// A read-only JSON data channel owned by an add-on.
#[allow(dead_code)]
pub struct AddonDataChannel {
    pub addon_id: &'static str,
    pub channel: &'static str,
}

/// Registered add-on data channels.  Empty until the first add-on is extracted.
pub static ADDON_DATA_CHANNELS: &[AddonDataChannel] = &[];

pub fn find_data_channel(addon_id: &str, channel: &str) -> Option<&'static AddonDataChannel> {
    ADDON_DATA_CHANNELS
        .iter()
        .find(|c| c.addon_id == addon_id && c.channel == channel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_widget_type_variant_round_trips_through_the_registry() {
        // The wire string serde writes for each registered variant must resolve
        // back to the same variant, and wire strings must be unique.
        let mut seen = std::collections::BTreeSet::new();
        for info in BUILTIN_WIDGET_TYPES {
            let serialized = serde_json::to_value(&info.widget_type).unwrap();
            assert_eq!(serialized, serde_json::json!(info.wire), "wire string for {}", info.wire);
            assert_eq!(widget_type_from_wire(info.wire), info.widget_type);
            assert!(seen.insert(info.wire), "duplicate wire string {}", info.wire);
        }
        assert_eq!(seen.len(), 31);
    }

    #[test]
    fn legacy_aliases_and_unknown_strings_keep_their_old_behavior() {
        assert_eq!(widget_type_from_wire("checkboxlist"), WidgetType::CheckboxList);
        assert_eq!(widget_type_from_wire("checkbox-list"), WidgetType::CheckboxList);
        assert_eq!(canonical_wire("checkboxlist"), "checkbox-list");
        assert_eq!(widget_type_from_wire("checkin-lookup"), WidgetType::CheckinLookup);
        assert_eq!(widget_type_from_wire("field-lookup"), WidgetType::FieldLookup);
        assert_eq!(widget_type_from_wire("scanner-input"), WidgetType::ScannerInput);
        assert_eq!(canonical_wire("weather"), "weather");
        // `embed` is a host-renderer name, not a stored widget type: it fell back to Text.
        assert_eq!(widget_type_from_wire("embed"), WidgetType::Text);
        assert_eq!(widget_type_from_wire(""), WidgetType::Text);
        assert!(resolve("not-a-widget").is_none());
    }

    #[test]
    fn only_weather_traffic_and_camera_are_marked_for_extraction() {
        let owned: Vec<_> = BUILTIN_WIDGET_TYPES
            .iter()
            .filter_map(|info| info.first_party_addon.map(|a| (info.wire, a)))
            .collect();
        assert_eq!(owned, vec![("weather", "weather"), ("camera", "camera"), ("traffic", "traffic")]);
    }

    #[test]
    fn no_data_channel_is_registered_yet() {
        assert!(ADDON_DATA_CHANNELS.is_empty());
        assert!(find_data_channel("weather", "forecast").is_none());
    }
}
