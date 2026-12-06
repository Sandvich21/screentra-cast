//! Isolation runtime, checkpoint 2a (widget tier): sandboxed widget assets, a
//! host-mediated data gateway and its limits.  Everything here is behind
//! `SCREENTRA_CAST_ADDON_WIDGETS` (on by default since Phase 3, `=0` turns it off); with the
//! flag off no route does anything, no file is read and no directory is created.  See
//! `docs/ADDON_REVAMP.md` (Phase 2a) for the threat model.
//!
//! A widget is signed HTML/JS from a verified v2 package.  It runs in a
//! `sandbox="allow-scripts"` null-origin iframe and can only talk to the host
//! shell through `postMessage` (`static/js/addon-widget-host.js`).  It cannot make
//! network requests: data comes from named channels its manifest declares, which
//! the host fetches through [`net::Fetcher`] (HTTPS only, fixed host, SSRF-safe,
//! pinned DNS, size/time/rate limited) with secrets injected host-side.
#![allow(dead_code)]

pub mod assets;
pub mod bus;
pub mod camera;
pub mod cgroup;
pub mod gateway;
pub mod http;
pub mod limits;
pub mod net;
pub mod provider;
pub mod scheduler;
pub mod secrets;
pub mod service;

#[cfg(test)]
mod tests;

use std::fmt;

/// Switch for the whole widget runtime (on by default since Phase 3; `=0` turns it off).
pub const ENV_WIDGETS: &str = "SCREENTRA_CAST_ADDON_WIDGETS";
/// Global kill switch honoured offline: if this file exists every widget route
/// answers 503 (design 6.8).  Default `/etc/screentra-cast/addons.disabled`.
pub const ENV_KILL_FILE: &str = "SCREENTRA_CAST_ADDONS_DISABLED_FILE";
const DEFAULT_KILL_FILE: &str = "/etc/screentra-cast/addons.disabled";
/// Protocol version of the widget host API (`host_api: "1"`).
pub const HOST_API_VERSION: &str = "1";

pub fn flag_enabled(value: Option<&str>) -> bool {
    matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("1" | "true" | "yes" | "on"))
}

/// Flags that are on unless explicitly switched off (Phase 3: widgets, providers and seeding, which the
/// bundled first-party add-ons need).  Only `0`, `false`, `no` and `off` disable; anything else, including
/// unset, leaves them on.
pub fn flag_default_on(value: Option<&str>) -> bool {
    !matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "false" | "no" | "off"))
}

pub fn kill_file_path() -> std::path::PathBuf {
    std::env::var(ENV_KILL_FILE)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from(DEFAULT_KILL_FILE))
}

/// An error with a stable class (never internals) and the HTTP status it maps to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl RuntimeError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> RuntimeError {
        RuntimeError { status, code, message: message.into() }
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for RuntimeError {}
