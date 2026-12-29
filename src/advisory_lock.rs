//! Session-level Postgres advisory locks for scheduled background jobs.
//!
//! Each job takes `pg_try_advisory_lock(hashtextextended('screentra.job.<name>', 0))`
//! on a dedicated connection outside the deadpool pool. Session locks belong to
//! the backend that acquired them, so a recycled pooled connection must never
//! hold one. Closing the dedicated connection (or losing the process) releases
//! the lock automatically.
//!
//! On a standalone server the lock is free, so every tick pays one lightweight
//! round trip and then runs. When several nodes share one database, at most one
//! node runs each job at a time.

use crate::api::ClientRepository;
use std::future::Future;
use std::sync::OnceLock;
use tokio::task::JoinHandle;
use tokio_postgres::Client;

/// Schedule runner (`src/schedule.rs`).
pub const JOB_SCHEDULE_RUNNER: &str = "schedule_runner";
/// Destination delivery worker (`src/destinations.rs`).
pub const JOB_DESTINATION_WORKER: &str = "destination_worker";
/// E-sign bridge monitor (`src/esign_bridge`).
pub const JOB_ESIGN_MONITOR: &str = "esign_monitor";
/// Google Directory sync (`src/google_directory`).
pub const JOB_DIRECTORY_SYNC: &str = "directory_sync";
/// Periodic maintenance loop (`src/main.rs`).
pub const JOB_MAINTENANCE: &str = "maintenance";
/// Add-on provider scheduler (`src/addon_runtime/scheduler.rs`).
pub const JOB_ADDON_SCHEDULER: &str = "addon_scheduler";
/// GitHub auto-update loop (`src/github_update.rs`).
pub const JOB_AUTO_UPDATE: &str = "auto_update";
/// Client update rollout progression (`src/client_updates.rs`).
pub const JOB_CLIENT_ROLLOUT: &str = "client_rollout";
/// CAP / NWS weather alert poller (`src/emergency_cap.rs`).
pub const JOB_EMERGENCY_CAP: &str = "emergency_cap_poller";

const TRY_LOCK_SQL: &str = "SELECT pg_try_advisory_lock(hashtextextended($1, 0))";
const UNLOCK_SQL: &str = "SELECT pg_advisory_unlock(hashtextextended($1, 0))";

static PROCESS_DATABASE_URL: OnceLock<String> = OnceLock::new();

/// Remember the process database URL for jobs that do not hold a repository
/// (the add-on provider scheduler). Tests that never call this keep running
/// those jobs without a cluster lock.
pub fn remember_database_url(url: &str) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return;
    }
    let _ = PROCESS_DATABASE_URL.set(trimmed.to_string());
}

/// Stable advisory-lock key for a scheduled job.
pub fn job_lock_key(job_name: &str) -> String {
    format!("screentra.job.{job_name}")
}

fn process_database_url() -> Option<String> {
    PROCESS_DATABASE_URL
        .get()
        .cloned()
        .or_else(|| crate::postgres::configured_database_url().ok())
}

/// Dedicated session that holds one job's advisory lock until [`JobLock::release`]
/// or drop.
pub struct JobLock {
    client: Option<Client>,
    connection: Option<JoinHandle<()>>,
    key: String,
    held: bool,
}

impl JobLock {
    /// Unlock, then close the dedicated connection. Safe to call more than once.
    pub async fn release(mut self) {
        self.release_inner().await;
    }

    async fn release_inner(&mut self) {
        if !self.held && self.client.is_none() && self.connection.is_none() {
            return;
        }
        self.held = false;
        if let Some(client) = self.client.take() {
            if let Err(error) = client.query_one(UNLOCK_SQL, &[&self.key]).await {
                log::debug!(
                    "advisory lock unlock for {} failed (connection close will release it): {error}",
                    self.key
                );
            }
            drop(client);
        }
        close_connection(self.connection.take()).await;
    }
}

impl Drop for JobLock {
    fn drop(&mut self) {
        // Drop cannot await `pg_advisory_unlock`. Closing the dedicated session
        // ends the backend and releases every session lock it held.
        self.held = false;
        self.client.take();
        if let Some(handle) = self.connection.take() {
            handle.abort();
        }
    }
}

async fn close_connection(handle: Option<JoinHandle<()>>) {
    if let Some(handle) = handle {
        handle.abort();
        let _ = handle.await;
    }
}

async fn open_dedicated(url: &str) -> Result<(Client, JoinHandle<()>), String> {
    let (config, connector, _) = crate::db_tls::config_and_connector(url)?;
    let (client, connection) = config
        .connect(connector)
        .await
        .map_err(|error| format!("PostgreSQL advisory-lock connection failed: {error}"))?;
    let handle = tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok((client, handle))
}

/// Try to take the session lock for `job_name` on a dedicated connection.
///
/// Returns `Ok(Some(lock))` when this process now holds the lock, `Ok(None)`
/// when another session already holds it, and `Err` on a connection or query
/// failure. Callers that skip a tick on error should use [`try_with_job_lock`].
pub async fn try_acquire(url: &str, job_name: &str) -> Result<Option<JobLock>, String> {
    let key = job_lock_key(job_name);
    let (client, connection) = match open_dedicated(url).await {
        Ok(pair) => pair,
        Err(error) => return Err(error),
    };
    let acquired = match client.query_one(TRY_LOCK_SQL, &[&key]).await {
        Ok(row) => row
            .try_get::<_, bool>(0)
            .map_err(|error| format!("PostgreSQL advisory-lock result for {key}: {error}")),
        Err(error) => Err(format!("PostgreSQL advisory-lock query for {key}: {error}")),
    };
    match acquired {
        Ok(true) => Ok(Some(JobLock {
            client: Some(client),
            connection: Some(connection),
            key,
            held: true,
        })),
        Ok(false) => {
            drop(client);
            close_connection(Some(connection)).await;
            Ok(None)
        }
        Err(error) => {
            drop(client);
            close_connection(Some(connection)).await;
            Err(error)
        }
    }
}

/// Run `work` only when this process acquires the job lock.
///
/// Returns `Some(result)` when the lock was acquired and `work` ran, or `None`
/// when another node holds the lock or the lock connection failed. Transient
/// errors are logged and treated as a skipped tick so a job loop never panics
/// and never leaks the dedicated connection.
pub async fn try_with_job_lock<T, F, Fut>(url: &str, job_name: &str, work: F) -> Option<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    match try_acquire(url, job_name).await {
        Ok(Some(lock)) => {
            let result = work().await;
            lock.release().await;
            Some(result)
        }
        Ok(None) => {
            log::debug!(
                "scheduled job {job_name}: advisory lock held by another node; skipping tick"
            );
            None
        }
        Err(error) => {
            log::warn!(
                "scheduled job {job_name}: could not take advisory lock ({error}); skipping tick"
            );
            None
        }
    }
}

/// Same as [`try_with_job_lock`], using the repository's database URL.
pub async fn try_with_job_lock_for_repo<T, F, Fut>(
    repository: &ClientRepository,
    job_name: &str,
    work: F,
) -> Option<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    try_with_job_lock(repository.database_url(), job_name, work).await
}

/// Run `work` under the job lock when a process database URL is known.
///
/// When no URL is configured (add-on runtime tests that never open Postgres),
/// the work still runs so standalone unit tests keep their previous behaviour.
pub async fn try_with_configured_job_lock<T, F, Fut>(job_name: &str, work: F) -> Option<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    match process_database_url() {
        Some(url) => try_with_job_lock(&url, job_name, work).await,
        None => Some(work().await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn job_lock_key_uses_the_stable_prefix() {
        assert_eq!(
            job_lock_key(JOB_SCHEDULE_RUNNER),
            "screentra.job.schedule_runner"
        );
        assert_eq!(
            job_lock_key(JOB_DESTINATION_WORKER),
            "screentra.job.destination_worker"
        );
        assert_eq!(
            job_lock_key(JOB_ESIGN_MONITOR),
            "screentra.job.esign_monitor"
        );
        assert_eq!(
            job_lock_key(JOB_DIRECTORY_SYNC),
            "screentra.job.directory_sync"
        );
        assert_eq!(job_lock_key(JOB_MAINTENANCE), "screentra.job.maintenance");
        assert_eq!(
            job_lock_key(JOB_ADDON_SCHEDULER),
            "screentra.job.addon_scheduler"
        );
        assert_eq!(job_lock_key(JOB_AUTO_UPDATE), "screentra.job.auto_update");
        assert_eq!(
            job_lock_key(JOB_EMERGENCY_CAP),
            "screentra.job.emergency_cap_poller"
        );
    }

    #[tokio::test]
    async fn acquire_is_exclusive_per_job_and_free_after_release() {
        let url = crate::test_db::fresh_url().await;
        let first = try_acquire(&url, JOB_SCHEDULE_RUNNER)
            .await
            .expect("first acquire")
            .expect("lock should be free");
        let blocked = try_acquire(&url, JOB_SCHEDULE_RUNNER)
            .await
            .expect("second acquire attempt");
        assert!(
            blocked.is_none(),
            "a second session must not take the same job lock"
        );
        let other = try_acquire(&url, JOB_MAINTENANCE)
            .await
            .expect("other job acquire")
            .expect("different job keys must not block each other");
        other.release().await;
        first.release().await;
        let again = try_acquire(&url, JOB_SCHEDULE_RUNNER)
            .await
            .expect("acquire after release")
            .expect("lock should be free after release");
        again.release().await;
    }

    #[tokio::test]
    async fn drop_releases_the_session_lock() {
        let url = crate::test_db::fresh_url().await;
        {
            let held = try_acquire(&url, JOB_DESTINATION_WORKER)
                .await
                .expect("acquire")
                .expect("lock should be free");
            assert!(try_acquire(&url, JOB_DESTINATION_WORKER)
                .await
                .expect("held attempt")
                .is_none());
            drop(held);
        }
        let mut acquired = None;
        for _ in 0..50 {
            match try_acquire(&url, JOB_DESTINATION_WORKER).await {
                Ok(Some(lock)) => {
                    acquired = Some(lock);
                    break;
                }
                Ok(None) => {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                Err(error) => panic!("acquire after drop: {error}"),
            }
        }
        acquired
            .expect("dropping the guard must release the session lock")
            .release()
            .await;
    }

    #[tokio::test]
    async fn try_with_job_lock_skips_while_held_and_runs_when_free() {
        let url = crate::test_db::fresh_url().await;
        let ran = Arc::new(AtomicBool::new(false));
        let held = try_acquire(&url, JOB_ESIGN_MONITOR)
            .await
            .expect("hold lock")
            .expect("lock should be free");
        let skipped = try_with_job_lock(&url, JOB_ESIGN_MONITOR, {
            let ran = ran.clone();
            move || async move {
                ran.store(true, Ordering::SeqCst);
            }
        })
        .await;
        assert!(skipped.is_none());
        assert!(!ran.load(Ordering::SeqCst));
        held.release().await;
        let ran_now = try_with_job_lock(&url, JOB_ESIGN_MONITOR, {
            let ran = ran.clone();
            move || async move {
                ran.store(true, Ordering::SeqCst);
                7
            }
        })
        .await;
        assert_eq!(ran_now, Some(7));
        assert!(ran.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn connection_errors_skip_without_panicking() {
        let ran = AtomicBool::new(false);
        let result = try_with_job_lock(
            "host=127.0.0.1 port=1 user=nobody dbname=none connect_timeout=1",
            JOB_AUTO_UPDATE,
            || async {
                ran.store(true, Ordering::SeqCst);
            },
        )
        .await;
        assert!(result.is_none());
        assert!(!ran.load(Ordering::SeqCst));
        let acquire = try_acquire(
            "host=127.0.0.1 port=1 user=nobody dbname=none connect_timeout=1",
            JOB_AUTO_UPDATE,
        )
        .await;
        assert!(acquire.is_err());
    }
}
