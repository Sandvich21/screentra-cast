//! Label printing: catalog, server-side 1-bit renderer, printers, and the job queue.
//!
//! `printers.kind` is `ql` (Brother QL raster, the current path) or `standard`
//! (office/IPP printers, added in later changes). Existing rows default to `ql`.

/// Brother QL printers. The current USB raster path.
pub const PRINTER_KIND_QL: &str = "ql";
/// Office / IPP Everywhere printers. Schema only in this change.
pub const PRINTER_KIND_STANDARD: &str = "standard";

/// Missing or blank kinds are treated as QL so older rows keep printing.
pub fn normalize_printer_kind(kind: &str) -> &'static str {
    if kind.trim() == PRINTER_KIND_STANDARD {
        PRINTER_KIND_STANDARD
    } else {
        PRINTER_KIND_QL
    }
}

pub mod api;
pub mod catalog;
pub mod convert;
pub mod ipp;
pub mod jobs;
pub mod office;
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

#[cfg(test)]
mod tests {
    use super::{normalize_printer_kind, PRINTER_KIND_QL, PRINTER_KIND_STANDARD};

    #[test]
    fn missing_or_unknown_printer_kind_stays_ql() {
        assert_eq!(normalize_printer_kind(""), PRINTER_KIND_QL);
        assert_eq!(normalize_printer_kind("ql"), PRINTER_KIND_QL);
        assert_eq!(normalize_printer_kind("QL-800"), PRINTER_KIND_QL);
        assert_eq!(normalize_printer_kind("standard"), PRINTER_KIND_STANDARD);
        assert_eq!(normalize_printer_kind(" standard "), PRINTER_KIND_STANDARD);
    }
}
