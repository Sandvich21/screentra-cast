//! Graceful shutdown.
//!
//! SIGTERM/SIGINT, or an in-app restart (`request`), stop the listeners from accepting new connections and let
//! in-flight requests finish. Long-lived connections (WebSockets, camera streams) would hold a drain open forever,
//! so the process exits after `DRAIN_TIMEOUT` whatever is still running. The exit status is the one requested:
//! 0 for a signal, `version::RESTART_EXIT_CODE` (75) for an in-app update so systemd starts the new binary.

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use tokio::sync::watch;

/// How long in-flight requests get after shutdown starts.
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

static EXIT_CODE: AtomicI32 = AtomicI32::new(0);

fn channel() -> &'static watch::Sender<bool> {
    static TX: OnceLock<watch::Sender<bool>> = OnceLock::new();
    TX.get_or_init(|| watch::channel(false).0)
}

/// Start a graceful shutdown that ends with `exit_code`. The first request wins; later ones keep its code.
pub fn request(exit_code: i32) {
    let tx = channel();
    if !*tx.borrow() {
        EXIT_CODE.store(exit_code, Ordering::SeqCst);
        tx.send_replace(true);
        // Never hang: whatever has not drained by then is cut off. (Not in unit tests: it would end the test run.)
        #[cfg(not(test))]
        std::thread::spawn(move || {
            std::thread::sleep(DRAIN_TIMEOUT);
            log::warn!("shutdown drain timed out after {DRAIN_TIMEOUT:?}; exiting with status {}", exit_code_requested());
            std::process::exit(exit_code_requested());
        });
    }
}

pub fn is_requested() -> bool {
    *channel().borrow()
}

pub fn exit_code_requested() -> i32 {
    EXIT_CODE.load(Ordering::SeqCst)
}

/// Resolves once shutdown has been requested.
pub async fn requested() {
    let mut rx = channel().subscribe();
    let _ = rx.wait_for(|stopping| *stopping).await;
}

/// Turn SIGTERM and SIGINT into a graceful shutdown with status 0.
pub fn install_signal_handlers() {
    tokio::spawn(async {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else {
                log::warn!("could not install shutdown signal handlers");
                return;
            };
            tokio::select! {
                _ = term.recv() => log::info!("SIGTERM received; draining connections"),
                _ = int.recv() => log::info!("SIGINT received; draining connections"),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        request(0);
    });
}

/// An axum-server handle that starts a graceful shutdown when one is requested.
pub fn axum_server_handle() -> axum_server::Handle<std::net::SocketAddr> {
    let handle = axum_server::Handle::new();
    let watcher = handle.clone();
    tokio::spawn(async move {
        requested().await;
        watcher.graceful_shutdown(Some(DRAIN_TIMEOUT));
    });
    handle
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_first_request_sets_the_exit_code_and_wakes_waiters() {
        let waiter = tokio::spawn(requested());
        assert!(!is_requested());
        request(75);
        request(0);
        tokio::time::timeout(Duration::from_secs(2), waiter).await.expect("waiter woke").unwrap();
        assert!(is_requested());
        assert_eq!(exit_code_requested(), 75, "a later request must not change the exit status");
    }
}
