use std::collections::HashSet;
use std::sync::{Arc, RwLock};

use axum::{extract::Request, http::StatusCode, middleware::Next, response::Response};

#[derive(Clone, Debug)]
pub(crate) struct AuthenticatedPrincipal {
    pub username: String,
    pub role: String,
}

use crate::auth::{extract_token, AuthState};

/// Routes that stay open without auth (player + telemetry + auth itself).
/// Anything outside this allowlist requires a valid session or bearer token.
pub const OPEN_ROUTES: &[&str] = &[
    "/api/auth/login",
    "/api/auth/status",
    "/api/setup/status",
    "/api/setup",
    "/api/clients/register",
    "/api/log",

    "/api/system/time",
    "/api/system/liveness",
    "/api/system/readiness",
    "/api/interactive/submit",
    // Interactive data submit: the handler itself requires a player
    // capability token or the enrolled client's credential.
    "/api/data/submit",
    // 2026-08-11: /api/ics-proxy is open so the calendar widget iframe
    // (no auth token) can fetch external ICS feeds. SSRF hardening is
    // still enforced by validate_proxy_url (no localhost/private IPs).
    "/api/ics-proxy",
    "/api/weather/forecast",
    "/api/traffic/events",
    "/api/traffic/map.png",
    // E-sign bridge: kiosks ask whether signing is available (a bare boolean, nothing else).
    "/api/esign-bridge/available",
    // Directory typeahead: the handler requires an adopted client's player
    // capability or device token and never returns the whole staff list.
    "/api/directory/search",
    // Check-in scan lookup: same kiosk auth as directory search. The handler
    // returns only the columns the published layout asked to show.
    "/api/checkin/lookup",
    // Dropdown options: same kiosk auth. The handler returns only the value
    // and label columns the live saved dropdown asked for.
    "/api/data/options",
    // Open download routes for anonymous installer access
    "/install/screentra-cast-installers.tar.gz",
    "/install/player-client.sh",
    "/install/player-client.sh.sig",
    "/install/player-client-bundle.tar.gz",
    "/install/player-client-bundle-install.sh",
    "/install/screentra-cast-signage-ca.crt",
];

fn is_client_release_artifact_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/install/releases/") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('/').collect();
    parts.len() == 2
        && !parts[0].is_empty()
        && parts[0]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        && (parts[1] == "player-client.sh" || parts[1] == "player-client.sh.sig")
}

fn is_client_resource_path(path: &str, expected: &[&str]) -> bool {
    let Some(rest) = path.strip_prefix("/api/clients/") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('/').collect();
    parts.len() == expected.len() + 1
        && !parts[0].is_empty()
        && parts[1..] == *expected
}

fn is_client_addon_package_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/clients/") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('/').collect();
    parts.len() == 4
        && !parts[0].is_empty()
        && parts[1] == "addons"
        && !parts[2].is_empty()
        && parts[3] == "package"
}

/// `/api/addons/{id}/media/{camera}` (Phase 5).
fn is_addon_media_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/addons/") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        [id, "media", cam] | [id, "media", cam, "ticket"] => !id.is_empty() && *id != "_v2" && !id.starts_with('.') && !cam.is_empty(),
        _ => false,
    }
}

/// `/api/addons/{id}/public`, `/api/addons/{id}/public/{channel}` and (Phase 6) `.../{channel}/image`.
fn is_addon_public_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/addons/") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('/').collect();
    let id_ok = |s: &str| !s.is_empty() && s != "_v2" && !s.starts_with('.');
    match parts.as_slice() {
        [id, "public"] => id_ok(id),
        [id, "public", channel] => id_ok(id) && !channel.is_empty(),
        [id, "public", channel, "image"] => id_ok(id) && !channel.is_empty(),
        _ => false,
    }
}

fn is_player_screenshot_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/clients/") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('/').collect();
    parts.len() == 2 && !parts[0].is_empty() && parts[1] == "screenshot"
}

fn is_display_state_path(path: &str) -> bool {
    if path == "/api/display-state" {
        return true;
    }
    let Some(rest) = path.strip_prefix("/api/display-state/") else {
        return false;
    };
    !rest.is_empty() && !rest.contains('/')
}

/// `/metrics` is readable without a session only from this host (a local Prometheus) or from the
/// addresses in `SIGNAGE_METRICS_ALLOW` (comma-separated IPs or CIDR networks); everyone else
/// needs an admin session. It used to be open to the whole network.
fn metrics_scrape_allowed(peer: Option<std::net::IpAddr>) -> bool {
    let allow: Vec<crate::auth::TrustedNet> = std::env::var("SIGNAGE_METRICS_ALLOW")
        .ok()
        .map(|value| value.split(',').filter_map(crate::auth::TrustedNet::parse).collect())
        .unwrap_or_default();
    metrics_scrape_allowed_with(peer, &allow)
}

fn metrics_scrape_allowed_with(peer: Option<std::net::IpAddr>, allow: &[crate::auth::TrustedNet]) -> bool {
    let Some(peer) = peer else {
        return false;
    };
    let peer = match peer {
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map(std::net::IpAddr::V4).unwrap_or(std::net::IpAddr::V6(v6)),
        other => other,
    };
    peer.is_loopback() || allow.iter().any(|net| net.contains(peer))
}

#[cfg(test)]
mod metrics_access_tests {
    use super::*;

    #[test]
    fn player_data_table_edit_route_is_transport_open_but_handler_authenticated() {
        assert!(is_open_path("/api/data/display/player/update", "POST"));
        assert!(!is_open_path("/api/data/display/player/update", "GET"));
        assert!(is_open_path("/api/data/display/lookup", "GET"));
        assert!(!is_open_path("/api/data/display/lookup", "POST"));
        assert!(is_open_path("/api/data/print-label", "POST"));
        assert!(!is_open_path("/api/data/print-label", "GET"));
        assert!(!is_open_path("/api/data/display/lookup/preview", "GET"));
        assert!(is_open_path("/api/data/display/triggers", "GET"));
        assert!(!is_open_path("/api/data/trigger-catalog", "GET"));
    }

    #[test]
    fn metrics_are_no_longer_an_open_route() {
        assert!(!is_open_path("/metrics", "GET"));
    }

    #[test]
    fn metrics_scrape_allowed_from_loopback_and_allow_list_only() {
        let allow = [crate::auth::TrustedNet::parse("192.168.10.0/24").unwrap()];
        assert!(metrics_scrape_allowed_with(Some("127.0.0.1".parse().unwrap()), &[]));
        assert!(metrics_scrape_allowed_with(Some("::1".parse().unwrap()), &[]));
        assert!(metrics_scrape_allowed_with(Some("192.168.10.7".parse().unwrap()), &allow));
        assert!(!metrics_scrape_allowed_with(Some("192.168.11.7".parse().unwrap()), &allow));
        assert!(!metrics_scrape_allowed_with(None, &allow));
    }
}

fn is_open_path(path: &str, method: &str) -> bool {
    if path == "/api/data/display/player" && method == "GET" {
        return true; // The handler authenticates and scopes the read to the assigned display.
    }
    if path == "/api/data/display/player/update" && method == "POST" {
        return true; // The handler authenticates the enrolled client and scopes the write to a published editable widget.
    }
    if path == "/api/data/display/lookup" && method == "GET" {
        return true; // The handler authenticates and scopes the lookup to the assigned display's published widget.
    }
    if path == "/api/data/print-label" && method == "POST" {
        return true; // The handler authenticates the kiosk and prints from the published button.
    }
    if path == "/api/data/display/triggers" && method == "GET" {
        return true; // The handler authenticates and scopes the trigger snapshot to the assigned display.
    }
    // The static fallback serves the login page, player pages, stylesheets,
    // scripts, and bundled assets before a session exists. Keep API, client,
    // upload, and install namespaces behind their explicit policies.
    if method == "GET"
        && !path.starts_with("/api/")
        && !path.starts_with("/clients/")
        && !path.starts_with("/uploads/")
        && !path.starts_with("/media/")
        && !path.starts_with("/install/")
        && path != "/metrics"
    {
        return true;
    }
    if OPEN_ROUTES.contains(&path) {
        let public_method = match path {
            "/api/auth/login" | "/api/setup" | "/api/clients/register" | "/api/log" | "/api/interactive/submit" | "/api/data/submit" => method == "POST",
            "/api/auth/status" | "/api/setup/status" | "/api/system" | "/api/system/time" | "/api/system/liveness" | "/api/system/readiness" | "/api/ics-proxy" | "/api/weather/forecast" | "/api/traffic/events" | "/api/traffic/map.png" | "/api/esign-bridge/available" | "/api/directory/search" | "/api/checkin/lookup" | "/api/data/options" | "/camera-stream.mjpeg" | "/install/screentra-cast-installers.tar.gz" | "/install/player-client.sh" | "/install/player-client.sh.sig" | "/install/player-client-bundle.tar.gz" | "/install/player-client-bundle-install.sh" | "/install/screentra-cast-signage-ca.crt" => method == "GET",
            _ => false,
        };
        if public_method {
            return true;
        }
    }
    if method == "GET" && is_client_release_artifact_path(path) {
        return true;
    }
    if (path == "/api/auth/google/login-url" || path == "/api/auth/google/callback")
        && method == "GET"
    {
        return true;
    }

    if path == "/api/setup/" && method == "POST" {
        return true;
    }

    if method == "POST" && is_client_resource_path(path, &["enroll"]) {
        return true;
    }
    // OPTIONS pre-flight for that endpoint.
    if method == "OPTIONS" && is_client_resource_path(path, &["enroll"]) {
        return true;
    }
    if method == "POST" && is_player_screenshot_path(path) {
        return true;
    }
    // Client command acknowledgements authenticate in the handler with the
    // enrolled per-client credential rather than an admin session.
    if method == "POST" && is_client_resource_path(path, &["command", "ack"]) {
        return true;
    }
    if let Some(rest) = path.strip_prefix("/api/clients/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() == 3 && parts[1] == "printers" && parts[2] == "report" && method == "POST" {
            return true;
        }
        if parts.len() == 3 && parts[1] == "print-jobs" && parts[2] == "next" && method == "GET" {
            return true;
        }
        if parts.len() == 4 && parts[1] == "print-jobs" && parts[3] == "status" && method == "POST" {
            return true;
        }
        if parts.len() == 2 && parts[1] == "print-jobs" && method == "POST" {
            return true;
        }
        if parts.len() == 2 && parts[1] == "print-requests" && method == "GET" {
            return true;
        }
    }
    if method == "GET" && path.starts_with("/api/print-jobs/") && path.ends_with("/kiosk-status") {
        return true;
    }
    if method == "POST" && is_client_resource_path(path, &["addons", "status"]) {
        return true;
    }
    // Players upload pull_logs bundles with the enrolled client token; the
    // handler authenticates and never accepts another client's credential.
    if method == "POST" && is_client_resource_path(path, &["diagnostics-bundle"]) {
        return true;
    }
    // Players ack emergency overlays with the enrolled client token or a
    // short-lived player capability; the handler performs the real check.
    if method == "POST" && is_client_resource_path(path, &["emergency-ack"]) {
        return true;
    }
    // Signed emergency webhook ingest authenticates with HMAC in the handler.
    if method == "POST"
        && (path == "/api/emergency/webhook"
            || (path.starts_with("/api/emergency/webhook/")
                && !path["/api/emergency/webhook/".len()..].contains('/')))
    {
        return true;
    }
    // Player config fetches (read-only) are open so enrolled players still work
    // without a session. Player writes (assign layout, set command) stay gated.
    if method == "GET" && (path == "/uploads" || path.starts_with("/uploads/")) {
        return true;
    }
    // Content-addressed media is fetched by players the same way as /uploads/.
    if method == "GET" && crate::prefetch::is_by_hash_path(path) {
        return true;
    }
    if method == "GET" {
        if is_client_resource_path(path, &["config"]) {
            return true;
        }
        // The renderer exchanges the enrolled client token for a short-lived
        // browser-player capability. The handler verifies the token before
        // returning it; middleware only lets the request reach that handler.
        if let Some(rest) = path.strip_prefix("/api/clients/") {
            let parts: Vec<&str> = rest.split('/').collect();
            if parts.len() == 3 && parts[1] == "player-capability" {
                return true;
            }
            // The browser player uses this client-scoped read with its
            // short-lived capability; the handler performs the real check.
            if parts.len() == 2 && parts[1] == "displays" {
                return true;
            }
        }
        // The addon inventory is read by enrolled players; the handler still
        // requires the per-client credential or an admin session.
        if is_client_resource_path(path, &["addons"]) {
            return true;
        }
        if is_client_addon_package_path(path) {
            return true;
        }
        // The privileged client updater authenticates this read with the
        // enrolled per-client token in the handler.
        if is_client_resource_path(path, &["update-check"]) {
            return true;
        }
        if is_client_resource_path(path, &["admin-users"]) {
            return true;
        }
        if let Some(rest) = path.strip_prefix("/api/clients/") {
            // /api/clients/{id}/displays/{index}/config — display-scoped config fetches
            let parts: Vec<&str> = rest.split('/').collect();
            if parts.len() == 4 && parts[1] == "displays" && parts[3] == "config" {
                return true;
            }
        }
        // Virtual-client metadata is dashboard state and remains protected by
        // the normal viewer capability; the player only needs display config.

        // Player command poll (read-only — clients pull to see if they have
        // a pending nudge/layout-assignment/etc. The handler still requires
        // the enrolled per-client token before returning a command.
        if is_client_resource_path(path, &["command"]) {
            return true;
        }
        // GET status, list templates, list layouts, list schedules etc. are read-only
        // — these remain open so a static page can still render a login redirect.
        if method == "GET" {
            // Player-facing read endpoints. Referenced by player.html (the
            // browser target on physical display devices) where the browser
            // has no auth cookie. Writes (PUT/POST/DELETE) stay gated.
            if path == "/api/displays" {
                return true;
            }
            if is_display_state_path(path) {
                return true;
            }
            // Layout fetches by enrolled players — player.js hits
            // /api/layouts/<id> for the assigned layout. Read-only, returns
            // widget geometry + template metadata. Writes (POST/PUT/DELETE)
            // stay gated.
            if path.ends_with("/propagation") {
                return false;
            }
            if path.starts_with("/api/layouts/") {
                let rest = &path["/api/layouts/".len()..];
                if rest.strip_suffix("/player").is_some_and(|layout_id| !layout_id.is_empty() && !layout_id.contains('/')) {
                    return true;
                }
                if !rest.is_empty()
                    && !rest.contains('/')
                    && rest != "approvals"
                    && rest != "approval-settings"
                {
                    return true;
                }
            }
            // Widget preset reads — actor pre-fetches /api/widget-presets/<id>
            // for any weather widget that references a preset UUID by its
            // template id, and inlines template_elements into the local
            // assigned-layout cache. Nested assets and exports remain protected.
            if path.starts_with("/api/widget-presets/") {
                let rest = &path["/api/widget-presets/".len()..];
                if !rest.is_empty() && !rest.contains('/') {
                    return true;
                }
            }
            // Read-only file browsing so the UI file picker can render before login.
            // Writes (POST/DELETE) stay gated.

            // /api/system/health — health probe for external monitoring
            // (Uptime Kuma, Prometheus blackbox, etc.). No secrets leak;
            // returns counts + version only.
            if path == "/api/system/health" {
                return true;
            }
            if path == "/api/weather/lookup" {
                return true;
            }
            // Public provider channels of first-party add-ons (Phase 3; the weather add-on that replaced
            // the open weather routes).  The handler only serves channels the signed manifest marks public,
            // for packages signed by a first-party key; everything else is 404.
            if is_addon_public_path(path) {
                return true;
            }
            // Phase 5: camera media (player capability + camera.view grant, or an admin; checked by the handler).
            if is_addon_media_path(path) {
                return true;
            }
            // News headlines are read by the player's news-template.html
            // iframe and by other internal consumers; gating them with
            // auth would break the iframe (no token available there).
            if path == "/api/news/headlines" {
                return true;
            }
            // Installed font list is read by the player runtime so it
            // can @font-face every woff2 the layouts reference. The
            // data is just a list of {family, weight, url} — not
            // sensitive — and the player is unauthenticated.
            if path == "/api/fonts/installed" {
                return true;
            }
            // Preview-status returns woff2 URLs for Google Font
            // families the picker wants to render. Same story: the
            // font-picker iframe is unauthenticated and the URLs
            // are same-origin /uploads/ paths that anyone can hit.
            if path == "/api/fonts/preview-status" {
                return true;
            }
            if path == "/api/fonts/full-preview-css" {
                // Same story: the runtime fetches this on every
                // page load to inject @font-face for installed
                // fonts. The URLs are same-origin /uploads/ paths
                // that anyone can hit anyway.
                return true;
            }
        }
    }
    false
}

fn is_unsafe_method(method: &str) -> bool {
    matches!(method, "POST" | "PUT" | "PATCH" | "DELETE")
}

fn has_bearer_authorization(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.starts_with("Bearer "))
        .unwrap_or(false)
}

fn required_capability(path: &str, method: &str) -> &'static str {
    if path == "/api/auth/step-up" || path == "/api/auth/logout" || path.starts_with("/api/account") {
        return "viewer";
    }
    if path == "/api/me" {
        return "viewer";
    }
    if path == "/api/settings" {
        return if is_unsafe_method(method) {
            "server_admin"
        } else {
            "viewer"
        };
    }
    if path == "/api/scope-catalog" {
        return "manage_users";
    }
    if path.starts_with("/api/users") {
        return "manage_users";
    }
    if path.starts_with("/api/backups") {
        return "manage_backups";
    }
    if path == "/api/audit" {
        return "view_audit";
    }
    if path == "/api/system/maintenance" || path == "/api/system/maintenance/read-only" {
        return "server_admin";
    }
    if path == "/api/version/update/apply"
        || path == "/api/version/update/rollback"
        || path == "/api/version/update/github/settings"
    {
        return "server_update";
    }
    if path.starts_with("/api/version/update/") {
        return "server_admin";
    }
    if path.starts_with("/api/interactive/submissions") {
        return "manage_submissions";
    }
    if path.starts_with("/api/layouts/") && path.ends_with("/publish") && method == "POST" {
        return "submit_layout_approval";
    }
    if path.starts_with("/api/layouts/") && path.ends_with("/rollback") && method == "POST" {
        return "publish_layout";
    }
    if path.starts_with("/api/layouts/approvals/")
        && (path.ends_with("/approve") || path.ends_with("/reject"))
        && method == "POST"
    {
        return "approve_layouts";
    }
    if path == "/api/layouts/approval-settings" {
        return "server_admin";
    }
    if path.starts_with("/api/google-directory") {
        return "server_admin";
    }
    if path == "/api/printers" && method == "GET" {
        return "manage_layouts";
    }
    if path.starts_with("/api/printers")
        || path.starts_with("/api/label-sizes")
        || path.starts_with("/api/print-settings")
    {
        return "server_admin";
    }
    if path.starts_with("/api/label-templates")
        || path.starts_with("/api/print-jobs")
        || (path.starts_with("/api/layouts/") && path.ends_with("/print-triggers"))
    {
        return if is_unsafe_method(method) { "manage_layouts" } else { "data_view" };
    }
    if path.starts_with("/api/hall-pass/") {
        if path == "/api/hall-pass/history.csv" {
            return "data_export";
        }
        return if is_unsafe_method(method) { "manage_layouts" } else { "data_view" };
    }
    if path.starts_with("/api/esign-bridge/") {
        // The layout editor lists the forms; everything else is the e-sign admin's.
        if path.starts_with("/api/esign-bridge/templates") && method == "GET" {
            return "manage_layouts";
        }
        return if is_unsafe_method(method) { "esign_manage" } else { "esign_view" };
    }
    if path == "/api/destinations/google/check" && method == "POST" {
        return "manage_layouts";
    }
    if path.starts_with("/api/deliveries/") && method == "POST" {
        return "manage_layouts";
    }
    if path == "/api/data" || path.starts_with("/api/data/") {
        if path.ends_with("/export.csv") {
            return "data_export";
        }
        if path.ends_with("/records") && method == "DELETE" {
            return "data_delete";
        }
        if path.ends_with("/reports") && method == "DELETE" {
            return "data_delete";
        }
        if path.ends_with("/purge") {
            return "server_admin";
        }
        return if is_unsafe_method(method) { "data_schema" } else { "data_view" };
    }
    if path.starts_with("/api/layouts")
        || path.starts_with("/api/layout-folders")
        || path.starts_with("/api/templates")
        || path.starts_with("/api/template-library")
        || path.starts_with("/api/scenes")
        || path.starts_with("/api/layout-sets")
    {
        return if is_unsafe_method(method) {
            "manage_layouts"
        } else {
            "viewer"
        };
    }
    if path.starts_with("/api/widget-presets") {
        return if path.ends_with("/export") && method == "GET" {
            "manage_presets"
        } else if is_unsafe_method(method) {
            "manage_presets"
        } else {
            "viewer"
        };
    }
    if path.starts_with("/api/display-overrides") {
        return if is_unsafe_method(method) {
            "manage_layouts"
        } else {
            "viewer"
        };
    }
    if path.starts_with("/api/files") {
        return if is_unsafe_method(method) {
            "manage_files"
        } else {
            "viewer"
        };
    }
    if path.starts_with("/api/fonts") {
        return if is_unsafe_method(method) {
            "manage_fonts"
        } else {
            "viewer"
        };
    }
    if path.starts_with("/api/schedules") {
        return if is_unsafe_method(method) {
            "manage_schedules"
        } else {
            "viewer"
        };
    }
    if path == "/api/display-state" || path.starts_with("/api/display-state/") {
        return if is_unsafe_method(method) {
            "control_displays"
        } else {
            "viewer"
        };
    }
    if path.starts_with("/api/client-releases") || path.starts_with("/api/client-rollouts") {
        return if is_unsafe_method(method) {
            "manage_clients"
        } else {
            "viewer"
        };
    }
    if path.starts_with("/api/emergency/webhooks") {
        return "server_admin";
    }
    if path.starts_with("/api/emergency/cap-feeds") {
        if path == "/api/emergency/cap-feeds/status" || !is_unsafe_method(method) {
            return "viewer";
        }
        return "server_admin";
    }
    if path.starts_with("/api/emergency") {
        return if is_unsafe_method(method) {
            "control_displays"
        } else {
            "viewer"
        };
    }
    if path.starts_with("/api/clients") {
        if path == "/api/clients/update-ring-bulk" && method == "POST" {
            return "manage_clients";
        }
        if path.ends_with("/update-ring") && method == "PATCH" {
            return "manage_clients";
        }
        if path == "/api/clients/discovered" && method == "GET" {
            return "manage_clients";
        }
        if path.starts_with("/api/clients/discovered/")
            && (path.ends_with("/dismiss") || path.ends_with("/adopt"))
            && method == "POST"
        {
            return "manage_clients";
        }
        if !is_unsafe_method(method) {
            return "viewer";
        }
        if path == "/api/clients/virtual" && method == "POST" {
            return "manage_clients";
        }
        if path.ends_with("/adopt") && method == "POST" {
            return "manage_clients";
        }
        if path.ends_with("/history") && method == "DELETE" {
            return "manage_clients";
        }
        if method == "DELETE" {
            let client_parts: Vec<&str> = path
                .strip_prefix("/api/clients/")
                .unwrap_or("")
                .split('/')
                .collect();
            if client_parts.len() == 3 && client_parts[1] == "commands" {
                return "manage_clients";
            }
        }
        let client_parts: Vec<&str> = path
            .strip_prefix("/api/clients/")
            .unwrap_or("")
            .split('/')
            .collect();
        if client_parts.len() == 1 && method == "DELETE" {
            return "manage_clients";
        }
        if path.ends_with("/virtual") && method == "DELETE" {
            return "manage_clients";
        }
        if path.ends_with("/assignment")
            || path.ends_with("/displays/bulk-assign")
            || path.ends_with("/displays/layout")
            || path == "/api/clients/assign-bulk"
        {
            return "assign_clients";
        }
        return "control_clients";
    }
    if path.starts_with("/api/addons/trusted-service") {
        return "manage_addons";
    }
    if path == "/api/addons" || path.starts_with("/api/addons/") {
        return if is_unsafe_method(method) {
            "manage_addons"
        } else {
            "viewer"
        };
    }
    if path == "/api/refresh" || path == "/api/clear-cache" || path == "/api/news/refresh" {
        return if is_unsafe_method(method) {
            "control_system"
        } else {
            "viewer"
        };
    }
    if path == "/api/system/time" && is_unsafe_method(method) {
        return "control_system";
    }
    if is_unsafe_method(method) {
        // Fail closed for any new state-changing endpoint until it receives
        // an explicit capability assignment.
        return "server_admin";
    }
    "viewer"
}

pub(crate) fn role_has_capability(role: &str, capability: &str) -> bool {
    if role == "admin" {
        return true;
    }
    match role {
        "layout-manager" => matches!(
            capability,
            "viewer"
                | "manage_layouts"
                | "publish_layout"
                | "submit_layout_approval"
                | "approve_layouts"
                | "manage_files"
                | "manage_fonts"
                | "manage_presets"
                | "data_view"
                | "data_schema"
                | "data_export"
        ),
        "operator" => matches!(
            capability,
            "viewer"
                | "control_clients"
                | "assign_clients"
                | "control_displays"
                | "manage_schedules"
                | "control_system"
        ),
        "viewer" => capability == "viewer",
        "contributor" => matches!(
            capability,
            "viewer"
                | "manage_layouts"
                | "manage_files"
                | "manage_fonts"
                | "submit_layout_approval"
        ),
        _ => false,
    }
}
fn required_step_up_scope(path: &str, method: &str) -> Option<String> {
    if path.starts_with("/api/addons/execution/approvals") && is_unsafe_method(method) {
        return Some("addon-execution-approval".to_string());
    }
    if path == "/api/version/update/apply"
        || path == "/api/version/update/rollback"
        || path == "/api/version/update/github/settings" {
        return Some("server-update".to_string());
    }
    // Client commands and display assignments are already protected by the
    // authenticated dashboard session, role capabilities, client enrollment,
    // and the server-side command allowlist. They intentionally do not use a
    // second step-up prompt.
    None
}

pub async fn require_auth(
    axum::extract::State(auth): axum::extract::State<AuthState>,
    req: Request,
    next: Next,
) -> Result<Response, (StatusCode, String)> {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    if is_open_path(&path, method.as_str()) {
        return Ok(next.run(req).await);
    }
    if path == "/metrics"
        && method == axum::http::Method::GET
        && metrics_scrape_allowed(crate::auth::peer_addr(req.extensions()))
    {
        return Ok(next.run(req).await);
    }
    let headers = req.headers();
    let secure_step_up = crate::auth::request_is_https(headers);
    let token = extract_token(headers)
        .ok_or((StatusCode::UNAUTHORIZED, "auth required".to_string()))?;
    let payload = auth
        .token_payload(&token)
        .await
        .ok_or((StatusCode::UNAUTHORIZED, "auth required".to_string()))?;
    if is_unsafe_method(method.as_str())
        && !has_bearer_authorization(headers)
        && headers.contains_key(axum::http::header::COOKIE)
    {
        crate::auth::csrf_check_state_change(headers)?;
    }
    let actual_role = payload
        .get("role")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let username = payload
        .get("sub")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    let capability = required_capability(&path, method.as_str());
    if !role_has_capability(actual_role, capability) {
        return Err((
            StatusCode::FORBIDDEN,
            format!("{capability} capability required"),
        ));
    }
    if let Some(scope) = required_step_up_scope(&path, method.as_str()) {
        let valid = crate::auth::extract_step_up_token(headers)
            .map(|step_up| auth.verify_step_up(&step_up, &username, &scope))
            .unwrap_or(false);
        if !valid {
            return Err((
                StatusCode::FORBIDDEN,
                "step-up authentication required".to_string(),
            ));
        }
    }
    let mut req = req;
    req.extensions_mut().insert(AuthenticatedPrincipal {
        username: username.clone(),
        role: actual_role.to_string(),
    });
    let mut response = next.run(req).await;
    if let Some(scope) = required_step_up_scope(&path, method.as_str()) {
        let cookie = auth.step_up_cookie_value(
            &username,
            &scope,
            secure_step_up,
        );
        if let Some(cookie) = cookie {
            if let Ok(value) = axum::http::HeaderValue::from_str(&cookie) {
                response
                    .headers_mut()
                    .append(axum::http::header::SET_COOKIE, value);
            }
        }
    }
    Ok(response)
}

#[cfg(test)]
mod authorization_tests {
    use super::*;

    /// Characterization: which weather/traffic/camera routes are reachable
    /// without a session and with which methods (must not change silently).
    #[test]
    fn golden_open_and_capability_routes_for_weather_traffic_camera() {
        let paths = [
            "/api/weather/forecast",
            "/api/weather/lookup",
            "/api/traffic/events",
            "/api/traffic/map.png",
            "/camera-stream.mjpeg",
        ];
        let methods = ["GET", "POST", "PUT", "DELETE"];
        let mut rows = serde_json::Map::new();
        for path in paths {
            let mut by_method = serde_json::Map::new();
            for method in methods {
                by_method.insert(method.to_string(), serde_json::Value::Bool(is_open_path(path, method)));
            }
            rows.insert(path.to_string(), serde_json::Value::Object(by_method));
        }
        let mut capabilities = serde_json::Map::new();
        for path in paths {
            capabilities.insert(
                path.to_string(),
                serde_json::Value::String(required_capability(path, "GET").to_string()),
            );
        }
        crate::golden::assert_golden(
            "routes_weather_traffic_camera",
            &serde_json::json!({"open": rows, "required_capability_get": capabilities}),
        );
    }


    #[test]
    fn static_gets_are_open_but_static_mutations_are_not() {
        assert!(is_open_path("/", "GET"));
        assert!(is_open_path("/index.html", "GET"));
        assert!(is_open_path("/player.html", "GET"));
        assert!(is_open_path("/css/main.css", "GET"));
        assert!(is_open_path("/js/app.js", "GET"));
        assert!(!is_open_path("/index.html", "POST"));
        assert!(!is_open_path("/js/app.js", "DELETE"));
        assert!(!is_open_path("/api/layouts", "GET"));
        assert!(is_open_path("/api/layouts/layout-1", "GET"));
        assert!(!is_open_path("/api/layouts/approvals", "GET"));
        assert!(!is_open_path("/api/layouts/approval-settings", "GET"));
        assert!(is_open_path("/api/layouts/layout-1/player", "GET"));
        assert!(!is_open_path("/api/layouts/layout-1/player/extra", "GET"));
        assert!(!is_open_path("/api/layouts/layout-1/revisions", "GET"));
        assert!(!is_open_path("/api/layouts/layout-1/render", "GET"));
        assert!(is_open_path("/api/widget-presets/preset-1", "GET"));
        assert!(!is_open_path("/api/widget-presets/preset-1/export", "GET"));
        assert!(is_open_path("/api/clients/client-1/displays", "GET"));
        assert!(!is_open_path("/api/clients/client-1/displays/0/extra", "GET"));
        assert!(is_open_path("/api/clients/client-1/player-capability/0", "GET"));
        // Phase 5: camera media is reachable (the handler authorizes); only that exact shape.
        assert!(is_open_path("/api/addons/screentra.camera/media/front", "GET"));
        assert!(!is_open_path("/api/addons/screentra.camera/media/front", "POST"));
        assert!(!is_open_path("/api/addons/_v2/media/front", "GET"));
        assert!(!is_open_path("/api/addons/screentra.camera/media/front/x", "GET"));
        assert!(is_open_path("/api/addons/screentra.camera/media/front/ticket", "GET"));
        assert!(!is_open_path("/api/addons/_v2/_cameras", "GET"));
        assert!(!is_open_path("/api/clients/client-1/player-capability/0/extra", "GET"));
        assert!(is_open_path("/install/player-client.sh", "GET"));
        assert!(is_open_path("/install/player-client.sh.sig", "GET"));
        assert!(is_open_path("/install/player-client-bundle.tar.gz", "GET"));
        assert!(is_open_path("/install/player-client-bundle-install.sh", "GET"));
        assert!(is_open_path("/install/screentra-cast-signage-ca.crt", "GET"));
        assert!(!is_open_path("/install/unknown.sh", "GET"));
        assert!(is_open_path("/install/releases/abc123/player-client.sh", "GET"));
        assert!(is_open_path("/install/releases/abc123/player-client.sh.sig", "GET"));
        assert!(!is_open_path("/install/releases/../player-client.sh", "GET"));
    }

    #[test]
    fn capabilities_are_scoped_by_operation() {
        assert!(role_has_capability("viewer", "viewer"));
        assert!(!role_has_capability("viewer", "control_clients"));
        assert!(role_has_capability("operator", "control_clients"));
        assert!(role_has_capability("operator", "assign_clients"));
        assert!(!role_has_capability("operator", "manage_layouts"));
        assert!(role_has_capability("layout-manager", "manage_layouts"));
        assert!(role_has_capability("layout-manager", "publish_layout"));
        assert!(!role_has_capability("layout-manager", "control_clients"));
        assert!(role_has_capability("admin", "manage_users"));
        assert!(role_has_capability("admin", "server_update"));
        assert!(role_has_capability("contributor", "manage_layouts"));
        assert!(role_has_capability("contributor", "manage_files"));
        assert!(!role_has_capability("contributor", "publish_layout"));
        assert!(role_has_capability("contributor", "submit_layout_approval"));
        assert!(role_has_capability("layout-manager", "approve_layouts"));
        assert!(!role_has_capability("contributor", "approve_layouts"));
        assert!(!role_has_capability("contributor", "assign_clients"));
        assert!(!role_has_capability("contributor", "manage_schedules"));
        assert!(!role_has_capability("contributor", "control_displays"));
        assert!(!role_has_capability("contributor", "manage_users"));
        assert_eq!(required_capability("/api/me", "GET"), "viewer");
        assert_eq!(required_capability("/api/settings", "GET"), "viewer");
        assert_eq!(required_capability("/api/settings", "PUT"), "server_admin");
    }

    #[test]
    fn github_update_routes_require_server_update_step_up() {
        assert_eq!(required_capability("/api/version/update/apply", "POST"), "server_update");
        assert_eq!(required_step_up_scope("/api/version/update/apply", "POST").as_deref(), Some("server-update"));
        assert_eq!(required_step_up_scope("/api/version/update/github/settings", "POST").as_deref(), Some("server-update"));
    }

    #[test]
    fn client_command_poll_is_open_only_for_get() {
        assert!(is_open_path("/api/clients/example/command", "GET"));
        assert!(is_open_path("/api/clients/example/addons", "GET"));
        assert!(!is_open_path("/api/clients/example/nested/command", "GET"));
        assert!(!is_open_path("/api/clients/example/addons/status/extra", "POST"));
        assert!(!is_open_path("/api/clients/example/nested/command/ack", "POST"));
        assert!(!is_open_path("/api/clients/example/command", "DELETE"));
        assert!(!is_open_path("/api/clients/example/displays/0/command", "DELETE"));
        assert!(is_open_path("/api/clients/example/command/ack", "POST"));
        assert!(is_open_path("/api/clients/example/diagnostics-bundle", "POST"));
        assert!(!is_open_path("/api/clients/example/diagnostics-bundle", "GET"));
        assert!(!is_open_path("/api/clients/example/diagnostics-bundles", "GET"));
        assert!(!is_open_path("/api/clients/example/nested/diagnostics-bundle", "POST"));
        assert!(is_open_path("/api/clients/example/emergency-ack", "POST"));
        assert!(!is_open_path("/api/clients/example/emergency-ack", "GET"));
        assert!(is_open_path("/api/emergency/webhook", "POST"));
        assert!(is_open_path("/api/emergency/webhook/ewh-1", "POST"));
        assert!(!is_open_path("/api/emergency/webhook/ewh-1", "GET"));
        assert!(!is_open_path("/api/emergency/webhooks", "GET"));
        assert!(!is_open_path("/api/emergency/webhooks", "POST"));
        assert!(is_open_path("/api/clients/example/enroll", "POST"));
        assert!(!is_open_path("/api/clients/example/nested/enroll", "POST"));
        assert!(is_open_path("/clients/example/screenshot", "POST"));
        assert!(!is_open_path("/clients/example/nested/screenshot", "POST"));
        assert!(!is_open_path("/api/clients/example/command/ack", "GET"));
        assert!(is_open_path("/clients/example/screenshot", "POST"));
        assert!(!is_open_path("/clients/example/screenshot", "GET"));
    }

    #[test]
    fn traffic_events_is_open_only_for_get() {
        assert!(is_open_path("/api/traffic/events", "GET"));
        assert!(!is_open_path("/api/traffic/events", "POST"));
        assert!(!is_open_path("/api/traffic/events", "PUT"));
        assert!(!is_open_path("/api/traffic/events", "PATCH"));
        assert!(!is_open_path("/api/traffic/events", "DELETE"));
    }

    #[test]
    fn traffic_map_is_open_only_for_get() {
        assert!(is_open_path("/api/traffic/map.png", "GET"));
        assert!(!is_open_path("/api/traffic/map.png", "POST"));
        assert!(!is_open_path("/api/traffic/map.png", "PUT"));
        assert!(!is_open_path("/api/traffic/map.png", "DELETE"));
    }

    #[test]
    fn removed_builtin_esign_routes_are_not_open_and_destination_routes_keep_their_policy() {
        // The built-in e-sign add-on (kiosk, portal, emailed links, PDF previews) was removed in 0.1.20.
        for (path, method) in [
            ("/api/esign/kiosk/config", "GET"), ("/api/esign/kiosk/identify", "POST"), ("/api/esign/portal/me", "GET"),
            ("/api/esign/link/sign", "POST"), ("/api/esign/preview/abc.pdf", "GET"), ("/api/esign/signers", "GET"),
        ] {
            assert!(!is_open_path(path, method), "{method} {path} must need a session");
        }
        assert_eq!(required_capability("/api/esign/signers", "POST"), "server_admin");
        assert_eq!(required_capability("/api/layouts/l1/test-submit", "POST"), "manage_layouts");
        assert_eq!(required_capability("/api/layouts/l1/deliveries", "GET"), "viewer");
        assert_eq!(required_capability("/api/deliveries/d1/retry", "POST"), "manage_layouts");
        assert_eq!(required_capability("/api/destinations/google", "GET"), "viewer");
        assert_eq!(required_capability("/api/destinations/google", "PUT"), "server_admin", "the Google key is for administrators only");
        assert_eq!(required_capability("/api/destinations/google", "DELETE"), "server_admin");
        assert_eq!(required_capability("/api/destinations/google/check", "POST"), "manage_layouts");
        assert!(!is_open_path("/api/layouts/l1/deliveries", "GET"));
        assert!(!is_open_path("/api/layouts/l1/test-submit", "POST"));
        assert!(role_has_capability("admin", "esign_manage"));
        assert!(!role_has_capability("layout-manager", "esign_view"));
        assert!(!role_has_capability("viewer", "esign_view"));
    }

    #[test]
    fn capability_policy_is_explicit_and_fails_closed() {
        assert_eq!(required_capability("/api/new-state-changing-route", "POST"), "server_admin");
        assert_eq!(required_capability("/api/layouts/one", "PUT"), "manage_layouts");
        assert_eq!(required_capability("/api/layouts/one/publish", "POST"), "submit_layout_approval");
        assert_eq!(required_capability("/api/layouts/one/rollback", "POST"), "publish_layout");
        assert_eq!(required_capability("/api/layouts/approvals/req-1/approve", "POST"), "approve_layouts");
        assert_eq!(required_capability("/api/layouts/approval-settings", "PUT"), "server_admin");
        assert_eq!(required_capability("/api/data/tables", "GET"), "data_view");
        assert_eq!(required_capability("/api/data/tables", "POST"), "data_schema");
        assert_eq!(required_capability("/api/data/tables/t1/fields/a", "PATCH"), "data_schema");
        assert_eq!(required_capability("/api/data/tables/t1/export.csv", "GET"), "data_export");
        assert_eq!(required_capability("/api/data/tables/t1/records", "DELETE"), "data_delete");
        assert_eq!(required_capability("/api/data/tables/t1/reports", "GET"), "data_view");
        assert_eq!(required_capability("/api/data/tables/t1/reports", "DELETE"), "data_delete");
        assert_eq!(required_capability("/api/data/tables/t1/reports/export.csv", "GET"), "data_export");
        assert_eq!(required_capability("/api/data/tables/t1/reporting-settings", "PATCH"), "data_schema");
        assert!(is_open_path("/api/data/submit", "POST"));
        assert!(!is_open_path("/api/data/submit", "GET"));
        assert!(is_open_path("/api/data/print-label", "POST"));
        assert_eq!(required_capability("/api/printers", "GET"), "manage_layouts");
        assert_eq!(required_capability("/api/printers", "POST"), "server_admin");
        assert_eq!(required_capability("/api/layouts/one/print-triggers", "PUT"), "manage_layouts");
        assert_eq!(required_capability("/api/layouts/one/print-triggers", "GET"), "data_view");
        // E-sign bridge: kiosks may only read the availability boolean; everything else is the admin's.
        assert!(is_open_path("/api/esign-bridge/available", "GET"));
        assert!(!is_open_path("/api/esign-bridge/available", "POST"));
        assert!(!is_open_path("/api/esign-bridge/status", "GET"));
        assert!(!is_open_path("/api/esign-bridge/pair", "POST"));
        assert_eq!(required_capability("/api/esign-bridge/pair", "POST"), "esign_manage");
        assert_eq!(required_capability("/api/esign-bridge/status", "GET"), "esign_view");
        assert_eq!(required_capability("/api/esign-bridge/templates", "GET"), "manage_layouts");
        assert!(is_open_path("/api/directory/search", "GET"));
        assert!(!is_open_path("/api/directory/search", "POST"));
        assert!(is_open_path("/api/checkin/lookup", "GET"));
        assert!(!is_open_path("/api/checkin/lookup", "POST"));
        assert!(is_open_path("/api/data/options", "GET"));
        assert!(!is_open_path("/api/data/options", "POST"));
        assert!(!is_open_path("/api/data/options/preview", "GET"));
        assert_eq!(required_capability("/api/data/options/preview", "GET"), "data_view");
        assert_eq!(required_capability("/api/data/display/lookup/preview", "GET"), "data_view");
        assert_eq!(required_capability("/api/data/tables/t1/purge", "POST"), "server_admin");
        assert!(!role_has_capability("layout-manager", "server_admin"));
        assert!(!is_open_path("/api/google-directory", "GET"));
        assert!(!is_open_path("/api/google-directory", "PUT"));
        assert!(!is_open_path("/api/google-directory/test", "POST"));
        assert!(!is_open_path("/api/google-directory/sync", "POST"));
        assert_eq!(required_capability("/api/google-directory", "GET"), "server_admin");
        assert_eq!(required_capability("/api/google-directory", "PUT"), "server_admin");
        assert_eq!(required_capability("/api/google-directory/sync", "POST"), "server_admin");
        assert!(!role_has_capability("viewer", "server_admin"));
        assert!(!role_has_capability("operator", "server_admin"));
        assert!(role_has_capability("admin", "server_admin"));
        assert_eq!(required_capability("/api/esign-bridge/templates/x/starter-layout", "POST"), "esign_manage");
        assert_eq!(required_capability("/api/hall-pass/status", "GET"), "data_view");
        assert_eq!(required_capability("/api/hall-pass/passes", "POST"), "manage_layouts");
        assert_eq!(required_capability("/api/hall-pass/history.csv", "GET"), "data_export");
        assert!(!is_open_path("/api/hall-pass/status", "GET"));
        assert!(!is_open_path("/api/hall-pass/passes", "POST"));
        assert!(!role_has_capability("layout-manager", "esign_manage"));
        assert!(!is_open_path("/api/data/tables", "GET"));
        assert!(role_has_capability("layout-manager", "data_schema"));
        assert!(!role_has_capability("layout-manager", "data_delete"));
        assert!(!role_has_capability("layout-manager", "data_pii_view"));
        assert!(!role_has_capability("operator", "data_view"));
        assert!(!role_has_capability("viewer", "data_view"));
        assert!(role_has_capability("admin", "data_pii_view"));
        assert_eq!(required_capability("/api/clients/one/nudge", "POST"), "control_clients");
        assert_eq!(required_capability("/api/clients/one/site-tags", "PATCH"), "control_clients");
        assert_eq!(required_capability("/api/clients/one/update-ring", "PATCH"), "manage_clients");
        assert_eq!(required_capability("/api/client-releases", "POST"), "manage_clients");
        assert_eq!(required_capability("/api/client-rollouts", "GET"), "viewer");
        assert_eq!(required_capability("/api/clients/one/assignment", "PUT"), "assign_clients");
        assert_eq!(required_capability("/api/backups", "GET"), "manage_backups");
        assert_eq!(required_capability("/api/version/update/apply", "POST"), "server_update");
        assert_eq!(required_capability("/api/version/update/github", "GET"), "server_admin");
        assert_eq!(required_capability("/api/audit", "GET"), "view_audit");
        assert_eq!(required_capability("/api/layouts/one", "GET"), "viewer");
        assert_eq!(required_capability("/api/clients/one", "DELETE"), "manage_clients");
        assert_eq!(
            required_capability("/api/clients/one/commands/cmd-1", "DELETE"),
            "manage_clients"
        );
        assert_eq!(required_capability("/api/clients/one/commands", "GET"), "viewer");
        assert_eq!(required_capability("/api/clients/virtual", "POST"), "manage_clients");
        assert_eq!(required_capability("/api/clients/discovered", "GET"), "manage_clients");
        assert_eq!(
            required_capability("/api/clients/discovered/ripley-1/dismiss", "POST"),
            "manage_clients"
        );
        assert_eq!(
            required_capability("/api/clients/discovered/ripley-1/adopt", "POST"),
            "manage_clients"
        );
        assert_eq!(required_capability("/api/clients", "GET"), "viewer");
        assert_eq!(required_capability("/api/display-overrides/x", "DELETE"), "manage_layouts");
        assert!(!role_has_capability("operator", "manage_clients"));
        assert!(!role_has_capability("layout-manager", "manage_clients"));
        assert!(!is_open_path("/api/system/time", "POST"));
        assert!(is_open_path("/api/system/time", "GET"));
        assert!(is_open_path("/uploads/images/photo.png", "GET"));
        assert!(is_open_path(
            "/media/by-hash/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "GET"
        ));
        assert!(!is_open_path("/media/by-hash/../secret", "GET"));
        assert!(is_open_path("/media/by-hash/abcd", "GET"));
        assert!(is_open_path("/api/display-state/display-1", "GET"));
        assert!(!is_open_path("/api/display-state/display-1/extra", "GET"));
        assert!(!is_open_path("/api/clients/example/virtual", "GET"));
        assert!(!is_open_path("/api/clients/virtual", "POST"));
    }

    #[test]
    fn addon_storage_routes_require_authenticated_addon_management_capability() {
        assert_eq!(
            required_capability("/api/addons/example.storage/storage/settings", "GET"),
            "viewer"
        );
        assert_eq!(
            required_capability("/api/addons/example.storage/storage/settings", "PUT"),
            "manage_addons"
        );
        assert_eq!(
            required_capability("/api/addons/example.storage/storage/settings", "DELETE"),
            "manage_addons"
        );
        assert_eq!(
            required_capability("/api/addons/trusted-service/staged", "GET"),
            "manage_addons"
        );
        assert_eq!(
            required_capability("/api/addons/trusted-service/staged/example", "DELETE"),
            "manage_addons"
        );
        assert_eq!(
            required_capability("/api/addons/weather-widget-standard-us-ca", "GET"),
            "viewer"
        );
        assert_eq!(
            required_capability("/api/addons/weather-widget-standard-us-ca", "PUT"),
            "manage_addons"
        );
        assert_eq!(
            required_capability("/api/addons/weather-widget-standard-us-ca", "DELETE"),
            "manage_addons"
        );
        assert_eq!(required_capability("/api/addons/install", "POST"), "manage_addons");
        assert_eq!(required_capability("/api/addons", "GET"), "viewer");
        assert_eq!(required_capability("/api/addons", "POST"), "manage_addons");
        assert!(!role_has_capability("viewer", "manage_addons"));
        assert!(!role_has_capability("operator", "manage_addons"));
    }

    #[test]
    fn step_up_scopes_cover_high_impact_operations() {
        assert_eq!(required_step_up_scope("/api/version/update/apply", "POST"), Some("server-update".to_string()));
        assert_eq!(required_step_up_scope("/api/version/update/github/settings", "POST"), Some("server-update".to_string()));
        assert_eq!(required_capability("/api/version/update/apply", "POST"), "server_update");
        assert_eq!(required_capability("/api/version/update/github", "GET"), "server_admin");
        assert_eq!(required_capability("/api/emergency/alerts", "GET"), "viewer");
        assert_eq!(required_capability("/api/emergency/alerts", "POST"), "control_displays");
        assert_eq!(required_capability("/api/emergency/alerts/one/clear", "POST"), "control_displays");
        assert_eq!(required_capability("/api/emergency/webhooks", "GET"), "server_admin");
        assert_eq!(required_capability("/api/emergency/webhooks", "POST"), "server_admin");
        assert_eq!(required_capability("/api/emergency/webhooks/one", "PATCH"), "server_admin");
        assert_eq!(required_capability("/api/emergency/webhooks/one", "DELETE"), "server_admin");
        assert_eq!(required_capability("/api/emergency/webhooks/one/rotate", "POST"), "server_admin");
        assert_eq!(required_capability("/api/emergency/cap-feeds", "GET"), "viewer");
        assert_eq!(required_capability("/api/emergency/cap-feeds", "POST"), "server_admin");
        assert_eq!(required_capability("/api/emergency/cap-feeds/status", "GET"), "viewer");
        assert_eq!(required_capability("/api/emergency/cap-feeds/one", "PATCH"), "server_admin");
        assert_eq!(required_capability("/api/emergency/cap-feeds/one/test", "POST"), "server_admin");
        assert!(!role_has_capability("operator", "server_admin"));
        assert!(!role_has_capability("viewer", "server_admin"));
        assert!(role_has_capability("operator", "control_displays"));
        assert!(!role_has_capability("viewer", "control_displays"));
        assert_eq!(required_capability("/api/system/maintenance", "GET"), "server_admin");
        assert_eq!(required_capability("/api/system/maintenance/read-only", "POST"), "server_admin");
        assert_eq!(required_step_up_scope("/api/clients/one/displays/0/layout", "POST"), None);
        assert_eq!(required_step_up_scope("/api/layouts/one/publish", "POST"), None);
        assert_eq!(required_step_up_scope("/api/addons/execution/approvals", "GET"), None);
        assert_eq!(
            required_step_up_scope("/api/addons/execution/approvals/example/approve", "POST"),
            Some("addon-execution-approval".to_string())
        );
        assert_eq!(
            required_step_up_scope(
                "/api/addons/execution/approvals/example/targets/client/approve",
                "POST",
            ),
            Some("addon-execution-approval".to_string())
        );
        assert_eq!(required_step_up_scope("/api/display-state", "POST"), None);
        assert_eq!(required_step_up_scope("/api/layouts/one", "PUT"), None);
        assert_eq!(required_step_up_scope("/api/clients/register", "POST"), None);
        assert_eq!(required_step_up_scope("/api/clients/one/assignment", "PUT"), None);
    }
}

pub fn spawn_gc(auth: AuthState) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
            auth.gc_revocations();
        }
    });
}

// Placeholder for future fine-grained roles. Not used yet.
#[allow(dead_code)]
pub struct RoleSet {
    pub revoked: Arc<RwLock<HashSet<String>>>,
}
