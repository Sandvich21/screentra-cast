//! Sealed PDF files on disk (migration 0016).
//!
//! New revisions are written to `<dir>/<pdf_sha256>.pdf` before the revision row is inserted; the row keeps only the
//! file name in `pdf_path`. Rows from before 0.1.17 have `pdf_b64` instead and are read from it. The file name is the
//! content hash, so rewriting an existing file is a no-op and a file left behind by a failed insert is harmless.
//! Integrity is still proven by `pdf_sha256` and the seal: verification hashes whatever bytes it reads.

use base64::Engine;
use std::io::Write;
use std::path::PathBuf;

/// `SCREENTRA_ESIGN_PDF_DIR`, else `pdfs` next to the seal key (default `<data dir>/esign/pdfs`).
pub fn pdf_dir() -> PathBuf {
    if let Ok(p) = std::env::var("SCREENTRA_ESIGN_PDF_DIR") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let key = super::seal::key_path();
    key.parent().map(|p| p.join("pdfs")).unwrap_or_else(|| PathBuf::from("pdfs"))
}

fn valid_name(name: &str) -> bool {
    name.len() == 68
        && name.ends_with(".pdf")
        && name[..64].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Write the sealed PDF (0600, atomically) and return the name to store in `pdf_path`.
pub fn store(pdf_sha256: &str, bytes: &[u8]) -> Result<String, String> {
    let name = format!("{pdf_sha256}.pdf");
    if !valid_name(&name) {
        return Err("invalid PDF hash".into());
    }
    let dir = pdf_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let path = dir.join(&name);
    if std::fs::metadata(&path).map(|m| m.len() == bytes.len() as u64).unwrap_or(false) {
        return Ok(name);
    }
    let tmp = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));
    let write = || -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        if let Ok(d) = std::fs::File::open(&dir) {
            let _ = d.sync_all();
        }
        Ok(())
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("write {}: {e}", path.display())
    })?;
    Ok(name)
}

/// Read a revision's PDF from `pdf_path` (new rows) or `pdf_b64` (rows from before 0.1.17).
pub fn load(pdf_path: Option<String>, pdf_b64: Option<String>) -> Result<Vec<u8>, String> {
    match pdf_path.filter(|p| !p.is_empty()) {
        Some(name) => {
            if !valid_name(&name) {
                return Err("invalid stored PDF name".into());
            }
            let path = pdf_dir().join(&name);
            std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))
        }
        None => base64::engine::general_purpose::STANDARD
            .decode(pdf_b64.unwrap_or_default())
            .map_err(|e| format!("decode stored PDF: {e}")),
    }
}
