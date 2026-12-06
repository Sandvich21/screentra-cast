//! Player capability hand-over without the page URL.
//!
//! The local cached renderer on a player box exchanges its client credential for a short-lived player capability
//! and used to put it in the live page URL (`#player_capability=…`).  It now POSTs it here as a form field and the
//! server returns `player.html` with the capability in an inert JSON block that `player.js` reads, so the token is
//! never part of the address, history entries or a Referer.  A plain GET of `/player.html` is unchanged.

use axum::body::Bytes;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};

/// Upper bound for the urlencoded form (a capability is a few hundred bytes).
const MAX_FORM_BYTES: usize = 16 * 1024;
const MAX_CAPABILITY_BYTES: usize = 4096;
pub(crate) const PLAYER_HTML_PATH: &str = "static/player.html";

/// `<payload>.<sig>`, both URL-safe base64 without padding (see `AuthState::issue_player_capability`).
fn valid_capability(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CAPABILITY_BYTES
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// The renderer hand-back URL must be the loopback renderer (`http://127.0.0.1:<port>/`).
fn valid_renderer_url(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else { return false };
    url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1") | Some("localhost") | Some("[::1]"))
        && url.port().is_some()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && value.len() <= 64
}

/// Builds the boot page: the template with an inert `application/json` block inserted before its first script.
pub(crate) fn boot_html(template: &str, capability: &str, renderer_url: Option<&str>) -> Result<String, &'static str> {
    if !valid_capability(capability) {
        return Err("invalid player capability");
    }
    if renderer_url.is_some_and(|u| !valid_renderer_url(u)) {
        return Err("invalid renderer url");
    }
    let mut boot = serde_json::json!({ "player_capability": capability });
    if let Some(url) = renderer_url {
        boot["renderer_url"] = serde_json::Value::String(url.to_string());
    }
    // `</script>` and HTML-significant characters cannot appear inside the block.
    let json = boot.to_string().replace('<', "\\u003c").replace('>', "\\u003e").replace('&', "\\u0026");
    let block = format!("<script id=\"screentra-player-boot\" type=\"application/json\">{json}</script>\n");
    let at = template.find("<script").unwrap_or_else(|| template.find("</body>").unwrap_or(template.len()));
    let mut out = String::with_capacity(template.len() + block.len());
    out.push_str(&template[..at]);
    out.push_str(&block);
    out.push_str(&template[at..]);
    Ok(out)
}

fn form_fields(body: &[u8]) -> (Option<String>, Option<String>) {
    let mut capability = None;
    let mut renderer = None;
    for (key, value) in url::form_urlencoded::parse(body) {
        match key.as_ref() {
            "player_capability" if capability.is_none() => capability = Some(value.into_owned()),
            "renderer_url" if renderer.is_none() && !value.is_empty() => renderer = Some(value.into_owned()),
            _ => {}
        }
    }
    (capability, renderer)
}

/// `POST /player.html` — form fields `player_capability` (required) and `renderer_url` (optional).
///
/// The capability is not verified here: the page only echoes it into its own document and every API call that
/// uses it verifies it.  Shape checks keep the echo inert.
pub(crate) async fn player_boot_handler(body: Bytes) -> Response {
    let bad = |msg: &'static str| (StatusCode::BAD_REQUEST, msg).into_response();
    if body.len() > MAX_FORM_BYTES {
        return (StatusCode::PAYLOAD_TOO_LARGE, "form too large").into_response();
    }
    let (capability, renderer) = form_fields(&body);
    let Some(capability) = capability else { return bad("player_capability required") };
    let template = match tokio::fs::read_to_string(PLAYER_HTML_PATH).await {
        Ok(t) => t,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "player page unavailable").into_response(),
    };
    match boot_html(&template, &capability, renderer.as_deref()) {
        Ok(html) => {
            let mut resp = (StatusCode::OK, html).into_response();
            let h = resp.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
            resp
        }
        Err(msg) => bad(msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMPLATE: &str = "<html><head></head><body><div id=\"player\"></div><script src=\"/js/player.js\"></script></body></html>";

    #[test]
    fn boot_block_goes_before_the_first_script() {
        let html = boot_html(TEMPLATE, "abc_DEF-123.sig_0", Some("http://127.0.0.1:3900/")).unwrap();
        let boot = html.find("screentra-player-boot").unwrap();
        assert!(boot < html.find("/js/player.js").unwrap());
        assert!(html.contains("\"player_capability\":\"abc_DEF-123.sig_0\""));
        assert!(html.contains("\"renderer_url\":\"http://127.0.0.1:3900/\""));
        assert!(html.contains("type=\"application/json\""));
    }

    #[test]
    fn capability_shape_is_enforced() {
        for bad in ["", "a b", "a<script>", "x\"y", "a/b", &"a".repeat(MAX_CAPABILITY_BYTES + 1)] {
            assert!(boot_html(TEMPLATE, bad, None).is_err(), "{bad:?} accepted");
        }
        assert!(boot_html(TEMPLATE, &"a".repeat(MAX_CAPABILITY_BYTES), None).is_ok());
    }

    #[test]
    fn renderer_url_must_be_loopback_root() {
        for ok in ["http://127.0.0.1:3900/", "http://localhost:3901/"] {
            assert!(boot_html(TEMPLATE, "cap", Some(ok)).is_ok(), "{ok} rejected");
        }
        for bad in [
            "https://127.0.0.1:3900/",
            "http://evil.example:3900/",
            "http://127.0.0.1/",
            "http://127.0.0.1:3900/x",
            "http://127.0.0.1:3900/?q=1",
            "http://127.0.0.1:3900/#f",
            "http://u:p@127.0.0.1:3900/",
            "javascript:alert(1)",
        ] {
            assert!(boot_html(TEMPLATE, "cap", Some(bad)).is_err(), "{bad} accepted");
        }
    }

    #[test]
    fn json_block_cannot_close_the_script() {
        // Not reachable with a valid capability, but the escaping must hold on its own.
        let html = boot_html("<body><script></script></body>", "cap", None).unwrap();
        let start = html.find("<script id=\"screentra-player-boot\"").unwrap();
        let block_end = start + html[start..].find("</script>").unwrap();
        assert_eq!(html[start..block_end].matches('<').count(), 1);
    }

    #[test]
    fn form_fields_take_first_values() {
        let (c, r) = form_fields(b"player_capability=a.b&renderer_url=http%3A%2F%2F127.0.0.1%3A3900%2F&player_capability=z");
        assert_eq!(c.as_deref(), Some("a.b"));
        assert_eq!(r.as_deref(), Some("http://127.0.0.1:3900/"));
        let (c, r) = form_fields(b"renderer_url=");
        assert!(c.is_none() && r.is_none());
    }

    #[test]
    fn shipped_player_html_has_the_boot_marker_and_a_script() {
        let template = std::fs::read_to_string(PLAYER_HTML_PATH).expect("static/player.html");
        assert!(template.contains("name=\"screentra-player-boot\" content=\"post\""));
        let html = boot_html(&template, "cap.sig", Some("http://127.0.0.1:3900/")).unwrap();
        assert!(html.find("screentra-player-boot\" type").unwrap() < html.find("/js/player.js").unwrap());
    }
}
