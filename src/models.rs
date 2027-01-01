use serde::{Deserialize, Serialize};

/// A widget is a single element placed on a layout (image, text, clock, video, web page).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Widget {
    pub id: String,
    #[serde(alias = "type")]
    pub widget_type: WidgetType,
    /// X position as percent of display width (0 - 100; legacy 0 - 1 values are normalized on save/start)
    pub x: f32,
    /// Y position as percent of display height (0 - 100; legacy 0 - 1 values are normalized on save/start)
    pub y: f32,
    /// Width as percent of display width (0 - 100; legacy 0 - 1 values are normalized on save/start)
    pub w: f32,
    /// Height as percent of display height (0 - 100; legacy 0 - 1 values are normalized on save/start)
    pub h: f32,
    /// Z-index for layering (higher = on top)
    pub z: i32,
    /// Widget-specific properties (e.g. text content, image URL, font size)
    pub props: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum WidgetType {
    Text,
    Image,
    Video,
    Clock,
    // Countdown. The editor exposes this widget type and writes it
    // to layouts as `countdown`, but the server has never had the
    // matching enum variant so the JSON deserializer rejected it
    // with "unknown variant" and the layout failed to save. The
    // player runtime now renders it (player.js `widget_type ===
    // 'countdown'` branch) so a Round-trip is safe.
    Countdown,
    Webpage,
    Rectangle,
    DateTime,
    Calendar,
    Weather,
    /// Browser-local camera widget. Capture is opt-in in the renderer and
    /// never uploads frames to the server.
    Camera,
    Traffic,
    Music,
    Sound,
    // News ticker. Added in Phase X so the Widget Templates editor
    // can build custom news layouts. Persisted as the JSON string
    // "news" so it round-trips with the existing db.rs match arm.
    News,
    // Interactive widget types. Added in Phase 4 so the editor can
    // save layouts containing these without serde rejecting unknown
    // variants. The runtime (player.js) handles them via
    // `data-interactive-*` attributes regardless of the variant name.
    Button,
    Dropdown,
    Checkbox,
    // The hyphenated form `checkbox-list` is what the editor and runtime
    // have always used. `rename_all = "lowercase"` on the enum strips
    // hyphens, so override the rename for this variant to keep the JSON
    // form consistent with the editor (`makeLayoutWidget` uses
    // `checkbox-list`) and the runtime (`buildWidgetHTML` checks for
    // `checkbox-list`).
    #[serde(rename = "checkbox-list")]
    CheckboxList,
    Radio,
    Textbox,
    Keyboard,
    /// Kiosk name lookup against the synced Google Workspace directory.
    /// The player shows matches only after a few characters, never the whole list.
    #[serde(rename = "directory-person")]
    DirectoryPerson,
    /// Shows who currently has a scanned device, from the latest open checkout.
    /// Kept so layouts saved before Field lookup still load and run.
    #[serde(rename = "checkin-lookup")]
    CheckinLookup,
    /// Looks up a row from a source widget value and displays another column.
    #[serde(rename = "field-lookup")]
    FieldLookup,
    /// Barcode/QR scanner input that commits on Enter or Tab.
    #[serde(rename = "scanner-input")]
    ScannerInput,
    #[serde(rename = "data-table-display")]
    DataTableDisplay,
    /// Straight line on a label template.
    Line,
    /// QR code on a label template.
    Qr,
    /// Code 128 barcode. Generic: labels, layouts, and widget templates.
    Barcode,
    /// Unified 2D/3D code (QR, Data Matrix, Code 128, and other symbologies).
    Code,
}

fn default_canvas_orientation() -> String { "landscape".to_string() }
fn default_layout_kind() -> String { "signage".to_string() }

/// A layout is a collection of widgets assigned to a specific display.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Layout {
    pub id: String,
    pub name: String,
    pub widgets: Vec<Widget>,
    /// True if this is an interactive layout (collects submissions)
    #[serde(default)]
    pub interactive: bool,
    /// Canvas orientation used by the layout editor: "landscape" or "portrait".
    #[serde(default = "default_canvas_orientation")]
    pub canvas_orientation: String,
    #[serde(default)]
    pub folder_id: Option<String>,
    /// Page type: "single", "interactive", or "set"
    #[serde(default)]
    pub page_type: String,
    /// Timing mode: "global" or "per_layout"
    #[serde(default)]
    pub timing_mode: String,
    /// Default duration in seconds for set items
    #[serde(default)]
    pub duration: i32,
    /// Shuffle set items
    #[serde(default)]
    pub shuffle: bool,
    /// Set items: [{layout_id, duration}]
    #[serde(default)]
    pub items: Vec<SetScheduleItem>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    /// Data-capture pin (table id, schema version, field specs) embedded at
    /// publish time so every revision snapshot records what it collects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_capture: Option<serde_json::Value>,
    /// Interactive look. Absent or version 0 keeps the classic widget markup.
    /// Version 1 is the shared theme (scale, controls, preview).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interactive_theme: Option<serde_json::Value>,
    /// `signage`, `interactive`, or `label`. Label layouts never show on displays or schedules.
    #[serde(default = "default_layout_kind")]
    pub kind: String,
    /// Optional UTC RFC 3339 instant when this layout becomes eligible to play.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish_at: Option<String>,
    /// Optional UTC RFC 3339 instant when this layout stops being eligible to play.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutRevision {
    pub layout_id: String,
    pub revision: i64,
    pub snapshot: Layout,
    pub created_at: String,
    #[serde(default)]
    pub published_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetScheduleItem {
    pub layout_id: String,
    #[serde(default)]
    pub duration: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutFolder {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

/// Database-level layout set entry (normalized storage).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutSetEntry {
    pub id: String,
    pub layout_set_id: String,
    pub layout_id: String,
    pub position: u32,
    pub interval_secs: Option<u32>,
    pub transition: Option<String>,
    /// Optional UTC RFC 3339 instant when this set entry becomes eligible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish_at: Option<String>,
    /// Optional UTC RFC 3339 instant when this set entry stops being eligible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutSetSummary {
    pub id: String,
    pub name: String,
    pub shuffle: bool,
    pub dwell_secs: u32,
    pub item_count: u32,
    pub created_at: String,
    pub updated_at: String,
}

/// Full layout set with resolved items (used in API responses).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutSetWithItems {
    pub id: String,
    pub name: String,
    pub shuffle: bool,
    pub dwell_secs: u32,
    pub items: Vec<LayoutSetEntry>,
    pub created_at: String,
    pub updated_at: String,
}


// ── Layout Set Request/Response Types ────────────────────────────────────────

/// Payload for creating a new layout set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateLayoutSet {
    pub id: String,
    pub name: String,
    pub shuffle: bool,
    #[serde(default = "default_dwell_secs")]
    pub dwell_secs: u32,
    #[serde(default)]
    pub items: Vec<CreateLayoutSetItem>,
}

fn default_dwell_secs() -> u32 { 30 }

/// Item in create payload — only layout_id and position are needed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateLayoutSetItem {
    pub layout_id: String,
    pub position: u32,
    #[serde(default)]
    pub interval_secs: Option<u32>,
    #[serde(default)]
    pub publish_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

/// Payload for updating an existing layout set (partial update).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateLayoutSet {
    pub name: Option<String>,
    pub shuffle: Option<bool>,
    #[serde(default)]
    pub dwell_secs: Option<u32>,
}

impl UpdateLayoutSet {
    /// Apply this partial update to an existing LayoutSetWithItems, returning a new one.
    pub fn apply_to(&self, mut set: LayoutSetWithItems) -> LayoutSetWithItems {
        if let Some(name) = &self.name {
            set.name = name.clone();
        }
        if let Some(shuffle) = self.shuffle {
            set.shuffle = shuffle;
        }
        if let Some(dwell_secs) = self.dwell_secs {
            set.dwell_secs = dwell_secs;
        }
        set.updated_at = chrono::Utc::now().to_rfc3339();
        set
    }
}

/// Payload for adding a layout to a set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddLayoutSetEntry {
    pub layout_id: String,
    pub position: u32,
    #[serde(default)]
    pub interval_secs: Option<u32>,
    #[serde(default)]
    pub publish_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

/// Payload for updating a single entry (partial update).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateLayoutSetEntry {
    #[serde(default)]
    pub position: Option<u32>,
    #[serde(default)]
    pub interval_secs: Option<u32>,
    #[serde(default)]
    pub publish_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    /// When true, clear `publish_at` even if the field is omitted as null.
    #[serde(default)]
    pub clear_publish_at: bool,
    /// When true, clear `expires_at` even if the field is omitted as null.
    #[serde(default)]
    pub clear_expires_at: bool,
}

/// A detected physical display.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub connector: String, // e.g. "DP-1"
    pub status: String,    // "connected" or "disconnected"
    pub enabled: bool,
    pub width_mm: u32,           // Physical width in mm
    pub height_mm: u32,          // Physical height in mm
    pub modes: Vec<DisplayMode>, // Supported resolutions
    pub current_mode: Option<DisplayMode>,
    pub label: String, // Human-friendly label
    // User-forced override dimensions (for adapters that report wrong EDID)
    pub override_width: Option<u32>,
    pub override_height: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_rate: f32,
}

/// System status for the management page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemStatus {
    pub hostname: String,
    pub os_name: String,
    pub os_version: String,
    pub uptime_seconds: u64,
    pub cpu_usage: f32,
    pub cpu_count: usize,
    pub memory_total: u64,
    pub memory_used: u64,
    pub disk_total: u64,
    pub disk_used: u64,
    pub cpu_temp: Option<f32>,
    pub displays: Vec<DisplayInfo>,
    pub service_status: String,
}

/// What display a layout should be shown on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayAssignment {
    pub display: String,
    pub layout_id: Option<String>,
}

/// Active display state — which layout is currently showing on which display.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayState {
    pub assignments: Vec<DisplayAssignment>,
}

/// Metadata for templates stored in the database.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateMeta {
    pub id: String,
    pub name: String,
    pub category: String,
    pub is_builtin: bool,
    pub created_at: String,
    #[serde(default = "default_template_type")]
    pub template_type: String,
    #[serde(default)]
    pub updated_at: String,
}

fn default_template_type() -> String { "page".to_string() }

/// Represents a system backup/snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Backup {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub file_path: String,
    pub size_bytes: u64,
    /// Consistency mode recorded when the archive was created, e.g. `consistent_read_only`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consistency_mode: Option<String>,
    /// True when the archive was taken under read-only maintenance / backup quiesce.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consistent_read_only: Option<bool>,
}

// ── Widget Presets ──────────────────────────────────────────
// A "widget preset" is a reusable bundle of default properties for a widget type.
// When a user drags a new widget onto the layout, they can pick a preset to seed
// the widget's props. Custom assets (e.g. weather icon overrides) are stored
// separately and looked up at render time.

/// Metadata for a widget preset (no props/assets — used in list views).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetPresetMeta {
    pub id: String,
    pub name: String,
    pub widget_type: String,
    #[serde(default)]
    pub is_builtin: bool,
    pub created_at: String,
    pub updated_at: String,
    /// Embed subtype from props (`page`, `google_slides`, `rss`). Omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_type: Option<String>,
}

/// A custom asset (e.g. weather icon) belonging to a widget preset.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetPresetAsset {
    pub id: String,
    pub preset_id: String,
    /// e.g. "weather_icon"
    pub kind: String,
    /// e.g. WMO code as a string ("0", "65", "95")
    pub key: String,
    /// URL or relative path to the custom asset
    pub url: String,
}

/// A full widget preset including its custom assets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetPreset {
    pub id: String,
    pub name: String,
    pub widget_type: String,
    /// JSON object of default widget props (e.g. `{ "color": "#fff", "font_size": 24 }`)
    pub props_json: String,
    pub created_at: String,
    pub updated_at: String,
    /// Custom assets (weather icons, etc.)
    #[serde(default)]
    pub assets: Vec<WidgetPresetAsset>,
}

/// One row from the `schedule_runs` audit log. Written by the
/// scheduler every time a schedule fires. The `target` field is
/// the display name for `switch_layout` actions, or the target
/// client id for `power_on` / `power_off`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ScheduleRun {
    pub id: i64,
    pub schedule_id: String,
    pub action: String,
    pub target: String,
    pub success: bool,
    pub message: Option<String>,
    pub occurred_at: String,
}

/// One security-relevant administrative or operator action.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub id: i64,
    pub actor: Option<String>,
    pub role: Option<String>,
    pub event_type: String,
    pub target: Option<String>,
    pub outcome: String,
    pub detail: Option<String>,
    pub occurred_at: String,
}

/// A cached RSS / Atom feed for a News widget.
///
/// `url` is the primary key. The maintenance loop refreshes any feed
/// whose `last_fetched_at` is older than the configured threshold
/// (default 5 minutes). The latest `headlines_json` is what the
/// player / news-template.html reads via GET /api/news/headlines.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewsFeed {
    pub url: String,
    #[serde(default)]
    pub title: String,
    /// JSON array of NewsHeadline objects.
    pub headlines_json: String,
    pub last_fetched_at: String,
    #[serde(default)]
    pub last_error: Option<String>,
    /// HTTP ETag from the last successful fetch (for conditional GETs).
    #[serde(default)]
    pub etag: Option<String>,
    /// Last-Modified header value from the last successful fetch.
    #[serde(default)]
    pub last_modified: Option<String>,
}

/// One headline parsed from an RSS / Atom feed. Just the fields the
/// ticker needs; the rest of the feed is ignored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewsHeadline {
    pub title: String,
    #[serde(default)]
    pub link: String,
    #[serde(default)]
    pub pub_date: String,
    #[serde(default)]
    pub source: String,
}

#[cfg(test)]
mod keyboard_layout_compat {
    use super::*;
    use serde_json::json;

    fn layout(value: serde_json::Value) -> Layout {
        serde_json::from_value(value).expect("layout json")
    }

    #[test]
    fn old_layouts_without_a_keyboard_dock_keep_their_geometry() {
        let raw = json!({
            "id": "lobby", "name": "Lobby",
            "widgets": [{
                "id": "keys", "widget_type": "keyboard",
                "x": 0.0, "y": 70.0, "w": 100.0, "h": 28.0, "z": 5,
                "props": {"label": "Keyboard", "mode": "full", "visibility": "on_focus"}
            }, {
                "id": "name", "type": "textbox",
                "x": 10.0, "y": 60.0, "w": 40.0, "h": 8.0, "z": 2,
                "props": {"label": "Name"}
            }]
        });
        let parsed = layout(raw);
        assert_eq!(parsed.widgets[0].widget_type, WidgetType::Keyboard);
        assert_eq!(parsed.widgets[1].widget_type, WidgetType::Textbox);
        assert_eq!(parsed.widgets[1].y, 60.0);
        assert!(parsed.widgets[1].props.get("open_state").is_none());
        assert!(parsed.widgets[0].props.get("dock").is_none());
        let back = serde_json::to_value(&parsed).unwrap();
        assert!(back.get("keyboard").is_none());
        let again = layout(back);
        assert_eq!(again.widgets[1].x, 10.0);
        assert_eq!(again.widgets[0].h, 28.0);
    }

    #[test]
    fn keyboard_dock_and_open_state_round_trip_without_moving_the_closed_layout() {
        let raw = json!({
            "id": "lobby", "name": "Lobby",
            "widgets": [{
                "id": "keys", "widget_type": "keyboard",
                "x": 0.0, "y": 72.0, "w": 100.0, "h": 26.0, "z": 8,
                "props": {
                    "mode": "full", "visibility": "on_focus",
                    "dock": {
                        "mode": "custom", "idle_seconds": 30, "duration_ms": 250,
                        "animate": true, "panel": "centered",
                        "key_color": "#334155", "key_text": "#ffffff", "key_scale": 1.1
                    }
                }
            }, {
                "id": "name", "widget_type": "textbox",
                "x": 10.0, "y": 64.0, "w": 40.0, "h": 8.0, "z": 2,
                "props": {"label": "Name", "open_state": {"x": 10.0, "y": 20.0, "w": 40.0, "h": 8.0, "hidden": false}}
            }, {
                "id": "logo", "widget_type": "image",
                "x": 4.0, "y": 4.0, "w": 20.0, "h": 12.0, "z": 1,
                "props": {"url": "/uploads/images/logo.png", "open_state": {"hidden": true}}
            }]
        });
        let parsed = layout(raw);
        assert_eq!(parsed.widgets[1].x, 10.0);
        assert_eq!(parsed.widgets[1].y, 64.0);
        assert_eq!(parsed.widgets[1].props["open_state"]["y"], 20.0);
        assert_eq!(parsed.widgets[0].props["dock"]["mode"], "custom");
        assert_eq!(parsed.widgets[0].props["dock"]["idle_seconds"], 30);
        assert_eq!(parsed.widgets[2].props["open_state"]["hidden"], true);
        assert_eq!(parsed.widgets[2].y, 4.0);
        let back = serde_json::to_value(&parsed).unwrap();
        assert_eq!(back["widgets"][1]["x"], 10.0);
        assert_eq!(back["widgets"][1]["y"], 64.0);
        assert_eq!(back["widgets"][1]["props"]["open_state"]["y"], 20.0);
        assert_eq!(back["widgets"][0]["props"]["dock"]["panel"], "centered");
        let again = layout(back);
        assert_eq!(again.widgets[0].props["dock"]["duration_ms"], 250);
        assert!(again.widgets[1].props["label"].as_str().unwrap() == "Name");
    }

    #[test]
    fn interactive_theme_is_optional_and_round_trips() {
        let classic = json!({"id": "l", "name": "Classic", "widgets": []});
        let parsed = layout(classic);
        assert!(parsed.interactive_theme.is_none());
        let back = serde_json::to_value(&parsed).unwrap();
        assert!(back.get("interactive_theme").is_none());
        let modern = json!({
            "id": "l", "name": "Modern", "widgets": [],
            "interactive_theme": {"version": 1, "preset": "dark", "accent": "#2563eb"}
        });
        let parsed_modern = layout(modern);
        assert_eq!(parsed_modern.interactive_theme.as_ref().unwrap()["version"], 1);
        assert_eq!(parsed_modern.interactive_theme.as_ref().unwrap()["preset"], "dark");
        let again = serde_json::to_value(&parsed_modern).unwrap();
        assert_eq!(again["interactive_theme"]["accent"], "#2563eb");
    }
}
