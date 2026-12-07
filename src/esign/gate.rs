//! The e-sign feature ships as the `screentra.esign` add-on. While that add-on
//! is disabled (or removed) every /api/esign route and the kiosk page answer
//! 404 and layouts bound to a form refuse new entries; nothing stored is
//! touched, so turning the add-on back on brings everything back.

use axum::{extract::Request, http::StatusCode, middleware::Next, response::{IntoResponse, Response}, Json};
use serde_json::json;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub use super::ADDON_ID;
/// Admin page id the add-on manifest may declare (see `addons::validate_manifest`).
pub const ADMIN_PAGE: &str = "esign";
const CACHE_FOR: Duration = Duration::from_secs(2);

static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    static TEST_FORCE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Tests run with the add-on treated as enabled unless they switch it off for
/// their own thread (each `#[tokio::test]` runs on its own current-thread runtime).
#[cfg(test)]
pub fn force_for_test(value: Option<bool>) { TEST_FORCE.with(|c| c.set(value)); }

pub fn enabled() -> bool {
    #[cfg(test)]
    {
        return TEST_FORCE.with(|c| c.get()).unwrap_or(true);
    }
    #[allow(unreachable_code)]
    {
        if let Ok(guard) = CACHE.lock() {
            if let Some((at, value)) = *guard {
                if at.elapsed() < CACHE_FOR {
                    return value;
                }
            }
        }
        let value = read_enabled();
        if let Ok(mut guard) = CACHE.lock() {
            *guard = Some((Instant::now(), value));
        }
        value
    }
}

fn read_enabled() -> bool {
    match crate::addons::list() {
        Ok(list) => list.iter().any(|a| a.manifest.id == ADDON_ID && a.enabled),
        Err(error) => {
            log::warn!("e-sign add-on state unreadable, treating as disabled: {error:?}");
            false
        }
    }
}

/// Called whenever add-on state changes so the switch takes effect at once.
pub fn invalidate() {
    if let Ok(mut guard) = CACHE.lock() {
        *guard = None;
    }
}

pub fn not_enabled() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"error": "Not found"}))).into_response()
}

pub async fn layer(req: Request, next: Next) -> Response {
    if !enabled() {
        return not_enabled();
    }
    next.run(req).await
}
