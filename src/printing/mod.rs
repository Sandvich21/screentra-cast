//! Label printing: catalog, server-side 1-bit renderer, printers, and the job queue.

pub mod api;
pub mod catalog;
pub mod convert;
pub mod jobs;
pub mod png1;
pub mod render;
pub mod store;
pub mod test_label;

pub use api::router;

pub async fn spawn_ready(repo: crate::api::ClientRepository) {
    if let Err(error) = store::ensure_ready(&repo).await {
        log::warn!("label printing catalog seed failed: {error}");
    }
}

pub async fn cleanup(repo: &crate::api::ClientRepository) -> Result<(u64, u64), String> {
    store::cleanup(repo).await
}
