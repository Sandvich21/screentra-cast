//! Printer URI checks and stored IPP capability mapping.
//! The management server never probes printer addresses. Players do that.

use serde_json::{json, Value};

pub fn validate_printer_host(host: &str) -> Result<String, String> {
    let host = host.trim();
    if host.is_empty() {
        return Err("printer address is required".into());
    }
    let lower = host.to_ascii_lowercase();
    if lower.contains("://") || lower.starts_with("file:") || lower.starts_with("smb:") {
        return Err("enter a printer IP or hostname, not a URL".into());
    }
    if host.contains('/') || host.contains('\\') || host.contains(' ') || host.contains('@') {
        return Err("printer address must be a host or IP".into());
    }
    if host.len() > 253 {
        return Err("printer address is too long".into());
    }
    Ok(host.to_string())
}

pub fn validate_printer_uri(uri: &str) -> Result<String, String> {
    let uri = uri.trim();
    let lower = uri.to_ascii_lowercase();
    if lower.starts_with("file:") || lower.starts_with("smb:") || lower.starts_with("http:") || lower.starts_with("https:") {
        return Err("printer URI must be ipp, ipps, or a localhost ipp-usb URI".into());
    }
    if !(lower.starts_with("ipp://") || lower.starts_with("ipps://")) {
        return Err("printer URI must be ipp:// or ipps://".into());
    }
    if uri.len() > 512 {
        return Err("printer URI is too long".into());
    }
    Ok(uri.to_string())
}

pub fn capabilities_from_report(report: &Value) -> Value {
    json!({
        "color_supported": report.get("color_supported").and_then(Value::as_bool).unwrap_or(false),
        "duplex_supported": report.get("duplex_supported").and_then(Value::as_bool).unwrap_or(false),
        "media_supported": report.get("media_supported").cloned().unwrap_or_else(|| json!([])),
        "media_ready": report.get("media_ready").cloned().unwrap_or_else(|| json!([])),
        "document_formats": report.get("document_formats").cloned().unwrap_or_else(|| json!([])),
        "printer_resolution": report.get("printer_resolution").cloned().unwrap_or(Value::Null),
        "printer_state": report.get("printer_state").cloned().unwrap_or(Value::Null),
        "printer_state_reasons": report.get("printer_state_reasons").cloned().unwrap_or_else(|| json!([])),
        "make_model": report.get("model").or_else(|| report.get("make_model")).cloned().unwrap_or(Value::Null),
        "uri": report.get("uri").cloned().unwrap_or(Value::Null),
    })
}

pub fn media_matches_page(page_size: &str, capabilities: &Value, default_media: &str) -> bool {
    let wanted = page_size.trim().to_ascii_lowercase();
    if wanted.is_empty() {
        return true;
    }
    let ready = capabilities.get("media_ready").and_then(Value::as_array);
    let names: Vec<String> = ready
        .into_iter()
        .flatten()
        .filter_map(|name| name.as_str().map(|s| s.to_ascii_lowercase()))
        .collect();
    if names.is_empty() {
        let fallback = default_media.trim().to_ascii_lowercase();
        return fallback.is_empty() || fallback == wanted || (wanted == "letter" && fallback.contains("letter")) || (wanted == "a4" && fallback.contains("a4"));
    }
    names.iter().any(|text| {
        if wanted == "a4" {
            text.contains("a4")
        } else {
            text.contains("letter") || text.contains("na_letter")
        }
    })
}

pub fn media_default(capabilities: &Value) -> &'static str {
    let ready = capabilities.get("media_ready").and_then(Value::as_array);
    let supported = capabilities.get("media_supported").and_then(Value::as_array);
    let names = ready.into_iter().flatten().chain(supported.into_iter().flatten());
    for name in names {
        let text = name.as_str().unwrap_or("").to_ascii_lowercase();
        if text.contains("a4") {
            return "a4";
        }
        if text.contains("letter") || text.contains("na_letter") {
            return "letter";
        }
    }
    "letter"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_printer_urls_and_hosts() {
        assert!(validate_printer_host("10.0.0.8").is_ok());
        assert!(validate_printer_host("office-printer.local").is_ok());
        assert!(validate_printer_host("file:///tmp/printer").is_err());
        assert!(validate_printer_host("smb://printer/share").is_err());
        assert!(validate_printer_host("ipp://10.0.0.8/ipp/print").is_err());
        assert!(validate_printer_uri("ipp://10.0.0.8:631/ipp/print").is_ok());
        assert!(validate_printer_uri("ipps://printer.local/ipp/print").is_ok());
        assert!(validate_printer_uri("file:///dev/usb/lp0").is_err());
        assert!(validate_printer_uri("smb://printer/lp").is_err());
        assert!(validate_printer_uri("http://10.0.0.8/").is_err());
    }

    #[test]
    fn media_default_prefers_ready_a4_or_letter() {
        assert_eq!(media_default(&json!({"media_ready": ["iso_a4_210x297mm"]})), "a4");
        assert_eq!(media_default(&json!({"media_supported": ["na_letter_8.5x11in"]})), "letter");
        assert_eq!(media_default(&json!({})), "letter");
    }

    #[test]
    fn media_ready_must_match_the_template_page() {
        assert!(media_matches_page("letter", &json!({"media_ready": ["na_letter_8.5x11in"]}), "letter"));
        assert!(!media_matches_page("letter", &json!({"media_ready": ["iso_a4_210x297mm"]}), "a4"));
        assert!(media_matches_page("a4", &json!({}), "a4"));
    }
}
