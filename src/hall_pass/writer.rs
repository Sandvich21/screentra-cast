//! Pluggable hall-pass writer transports. Hardware NFC drivers are not implemented yet;
//! `none_download` is the only active transport (PNG preview / download for Santek's app).

use serde_json::{json, Value};

pub const ACTIVE_TRANSPORT: &str = "none_download";

pub const KNOWN_TRANSPORTS: &[(&str, &str, bool)] = &[
    ("none_download", "Download / Preview Only", true),
    ("acr1552u_pcsc", "ACS ACR1552U-MF (PC/SC)", false),
    ("rc_s300_pcsc", "Sony RC-S300 (PC/SC)", false),
    ("rc_s300_webusb", "Sony RC-S300 (WebUSB)", false),
    ("vendor_sdk", "Santek vendor SDK", false),
];

pub fn is_known(id: &str) -> bool {
    KNOWN_TRANSPORTS.iter().any(|(known, _, _)| *known == id)
}

pub fn is_active(id: &str) -> bool {
    KNOWN_TRANSPORTS
        .iter()
        .any(|(known, _, active)| *known == id && *active)
}

/// Queue a write. Only `none_download` succeeds; other transports stay stubs until hardware testing.
pub fn queue_write(transport: &str, _pass_id: &str, idle: bool) -> Result<Value, String> {
    let id = if transport.is_empty() {
        ACTIVE_TRANSPORT
    } else {
        transport
    };
    if !is_known(id) {
        return Err(format!("Unknown writer transport {id}"));
    }
    if !is_active(id) {
        return Err(format!(
            "Writer transport {id} is not available yet. Use Download / Preview Only until ACS ACR1552U-MF bench testing is complete."
        ));
    }
    Ok(json!({
        "transport": ACTIVE_TRANSPORT,
        "queued": false,
        "download": true,
        "idle": idle,
        "note": "Download / Preview Only is active. Load the PNG with Santek's mobile app. ACS ACR1552U-MF testing is pending.",
    }))
}

pub fn status() -> Value {
    json!({
        "active": ACTIVE_TRANSPORT,
        "label": "Download / Preview Only",
        "hardware_pending": true,
        "hardware_note": "ACS ACR1552U-MF NFC reader/writer bench testing is pending. PNG preview and download work now for Santek's mobile app.",
        "transports": KNOWN_TRANSPORTS.iter().map(|(id, label, active)| json!({
            "id": id, "label": label, "active": active,
        })).collect::<Vec<_>>(),
    })
}
