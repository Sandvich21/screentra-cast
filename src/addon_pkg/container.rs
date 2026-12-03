//! The `.scpkg` container: a gzip-compressed tar holding `manifest.json`,
//! `manifest.sig` and the files the manifest lists.
//!
//! Reading never extracts to disk: the archive is parsed in memory under hard
//! limits (compressed size, decompressed size, entry count, per-file size) and
//! every entry is checked for path traversal, absolute paths, duplicate names
//! and non-regular types (symlinks, hard links, devices, FIFOs) *before* any
//! byte is trusted.  Writing is deterministic: sorted paths, zero mtimes, fixed
//! owner and mode, so packing the same inputs yields the same bytes.

use super::manifest::{
    validate_relative_path, MANIFEST_FILE, MAX_FILES, MAX_MANIFEST_BYTES, SIGNATURE_FILE,
};
use super::{io_err, sha256_hex, PkgError, PkgResult};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::Path;
use tar::{Archive, Builder, EntryType, Header};

#[derive(Debug, Clone)]
pub struct Limits {
    pub max_compressed_bytes: usize,
    pub max_total_bytes: u64,
    pub max_file_bytes: u64,
    pub max_entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_compressed_bytes: 64 * 1024 * 1024,
            max_total_bytes: 64 * 1024 * 1024,
            max_file_bytes: 32 * 1024 * 1024,
            max_entries: MAX_FILES + 64,
        }
    }
}

const MAX_SIGNATURE_BYTES: u64 = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPackage {
    pub manifest_bytes: Vec<u8>,
    pub signature_bytes: Option<Vec<u8>>,
    pub files: BTreeMap<String, Vec<u8>>,
    /// SHA-256 of the archive exactly as received.
    pub package_sha256: String,
}

/// `manifest.sig` contents: a signature over the exact `manifest.json` bytes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SignatureEnvelope {
    pub key_id: String,
    pub alg: String,
    /// base64 Ed25519 signature
    pub sig: String,
    pub signed_at: String,
}

struct LimitedReader<R> {
    inner: R,
    remaining: u64,
}

impl<R: Read> Read for LimitedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            // Distinguish "exactly at the limit and finished" from "more data".
            let mut probe = [0u8; 1];
            return match self.inner.read(&mut probe)? {
                0 => Ok(0),
                _ => Err(io::Error::new(io::ErrorKind::InvalidData, "decompressed size limit exceeded")),
            };
        }
        let max = buf.len().min(self.remaining.min(usize::MAX as u64) as usize);
        let n = self.inner.read(&mut buf[..max])?;
        self.remaining -= n as u64;
        Ok(n)
    }
}

fn container_err(message: impl Into<String>) -> PkgError {
    PkgError::new("invalid_container", message)
}

pub fn read_package(path: &Path, limits: &Limits) -> PkgResult<RawPackage> {
    let metadata = std::fs::symlink_metadata(path).map_err(|e| io_err("open package", e))?;
    if !metadata.is_file() {
        return Err(container_err("package path is not a regular file"));
    }
    if metadata.len() > limits.max_compressed_bytes as u64 {
        return Err(PkgError::new("too_large", "package is too large"));
    }
    let bytes = std::fs::read(path).map_err(|e| io_err("read package", e))?;
    read_package_bytes(&bytes, limits)
}

pub fn read_package_bytes(bytes: &[u8], limits: &Limits) -> PkgResult<RawPackage> {
    if bytes.len() > limits.max_compressed_bytes {
        return Err(PkgError::new("too_large", "package is too large"));
    }
    let package_sha256 = sha256_hex(bytes);
    let decoder = LimitedReader { inner: GzDecoder::new(bytes), remaining: limits.max_total_bytes + 1024 * 1024 };
    let mut archive = Archive::new(decoder);
    let entries = archive.entries().map_err(|e| container_err(format!("unreadable archive: {e}")))?;

    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut directories: BTreeSet<String> = BTreeSet::new();
    let mut total: u64 = 0;
    for (index, entry) in entries.enumerate() {
        if index >= limits.max_entries {
            return Err(PkgError::new("too_large", "package has too many entries"));
        }
        let mut entry = entry.map_err(|e| container_err(format!("unreadable archive entry: {e}")))?;
        let raw_path = entry.path_bytes().into_owned();
        let text = std::str::from_utf8(&raw_path).map_err(|_| container_err("entry path is not UTF-8"))?;
        let text = text.strip_prefix("./").unwrap_or(text);
        let kind = entry.header().entry_type();
        match kind {
            EntryType::Directory => {
                let trimmed = text.trim_end_matches('/');
                if !trimmed.is_empty() {
                    validate_relative_path(trimmed)?;
                    directories.insert(trimmed.to_string());
                }
                continue;
            }
            EntryType::Regular | EntryType::Continuous => {}
            EntryType::Symlink | EntryType::Link => {
                return Err(PkgError::new("link_rejected", "package contains a symbolic or hard link"));
            }
            _ => return Err(PkgError::new("special_file_rejected", "package contains a special file")),
        }
        validate_relative_path(text)?;
        let size = entry.header().size().map_err(|_| container_err("bad entry size"))?;
        let cap = if text == SIGNATURE_FILE {
            MAX_SIGNATURE_BYTES
        } else if text == MANIFEST_FILE {
            MAX_MANIFEST_BYTES as u64
        } else {
            limits.max_file_bytes
        };
        if size > cap {
            return Err(PkgError::new("too_large", "package entry is too large"));
        }
        total = total.saturating_add(size);
        if total > limits.max_total_bytes {
            return Err(PkgError::new("too_large", "package contents are too large"));
        }
        let mut data = Vec::with_capacity(size.min(1 << 20) as usize);
        (&mut entry)
            .take(cap + 1)
            .read_to_end(&mut data)
            .map_err(|e| container_err(format!("unreadable archive entry: {e}")))?;
        if data.len() as u64 != size {
            return Err(container_err("entry size does not match its header"));
        }
        if files.insert(text.to_string(), data).is_some() {
            return Err(container_err("package contains a duplicate entry"));
        }
    }
    // A name cannot be both a file and a directory prefix.
    for path in files.keys() {
        let mut prefix = String::new();
        let parts: Vec<&str> = path.split('/').collect();
        for part in &parts[..parts.len() - 1] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            if files.contains_key(&prefix) {
                return Err(container_err("a file path is also used as a directory"));
            }
        }
    }
    for dir in &directories {
        if files.contains_key(dir) {
            return Err(container_err("a file path is also used as a directory"));
        }
    }

    let manifest_bytes = files
        .remove(MANIFEST_FILE)
        .ok_or_else(|| container_err("package has no manifest.json"))?;
    let signature_bytes = files.remove(SIGNATURE_FILE);
    Ok(RawPackage { manifest_bytes, signature_bytes, files, package_sha256 })
}

/// Deterministically encode a package.
pub fn encode_package(
    manifest_bytes: &[u8],
    signature_bytes: Option<&[u8]>,
    files: &BTreeMap<String, Vec<u8>>,
) -> PkgResult<Vec<u8>> {
    let encoder = GzEncoder::new(Vec::new(), Compression::new(6));
    let mut builder = Builder::new(encoder);
    let mut append = |path: &str, data: &[u8]| -> PkgResult<()> {
        let mut header = Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_entry_type(EntryType::Regular);
        builder
            .append_data(&mut header, path, data)
            .map_err(|e| io_err("write package entry", e))
    };
    append(MANIFEST_FILE, manifest_bytes)?;
    if let Some(signature) = signature_bytes {
        append(SIGNATURE_FILE, signature)?;
    }
    for (path, data) in files {
        validate_relative_path(path)?;
        if path == MANIFEST_FILE || path == SIGNATURE_FILE {
            return Err(container_err("reserved file name"));
        }
        append(path, data)?;
    }
    let encoder = builder.into_inner().map_err(|e| io_err("finish package", e))?;
    encoder.finish().map_err(|e| io_err("compress package", e))
}

/// Read a source directory for packing.  Symlinks and special files are
/// rejected; `manifest.json` is returned separately and `manifest.sig` ignored.
pub fn collect_directory(dir: &Path, limits: &Limits) -> PkgResult<(Vec<u8>, BTreeMap<String, Vec<u8>>)> {
    fn walk(
        root: &Path,
        current: &Path,
        depth: usize,
        limits: &Limits,
        total: &mut u64,
        out: &mut BTreeMap<String, Vec<u8>>,
    ) -> PkgResult<()> {
        if depth > 16 {
            return Err(container_err("directory is nested too deeply"));
        }
        let mut names: Vec<_> = std::fs::read_dir(current)
            .map_err(|e| io_err("read directory", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| io_err("read directory", e))?;
        names.sort_by_key(|e| e.file_name());
        for entry in names {
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path).map_err(|e| io_err("inspect file", e))?;
            let file_type = metadata.file_type();
            if file_type.is_symlink() {
                return Err(PkgError::new("link_rejected", "source directory contains a symbolic link"));
            }
            if file_type.is_dir() {
                walk(root, &path, depth + 1, limits, total, out)?;
                continue;
            }
            if !file_type.is_file() {
                return Err(PkgError::new("special_file_rejected", "source directory contains a special file"));
            }
            let relative = path.strip_prefix(root).map_err(|_| container_err("path escaped the source directory"))?;
            let text = relative
                .to_str()
                .ok_or_else(|| container_err("file name is not UTF-8"))?
                .replace(std::path::MAIN_SEPARATOR, "/");
            validate_relative_path(&text)?;
            if metadata.len() > limits.max_file_bytes {
                return Err(PkgError::new("too_large", "file is too large"));
            }
            *total = total.saturating_add(metadata.len());
            if *total > limits.max_total_bytes || out.len() >= limits.max_entries {
                return Err(PkgError::new("too_large", "source directory is too large"));
            }
            out.insert(text, std::fs::read(&path).map_err(|e| io_err("read file", e))?);
        }
        Ok(())
    }
    let metadata = std::fs::symlink_metadata(dir).map_err(|e| io_err("open source directory", e))?;
    if !metadata.is_dir() {
        return Err(container_err("source is not a directory"));
    }
    let mut files = BTreeMap::new();
    let mut total = 0u64;
    walk(dir, dir, 0, limits, &mut total, &mut files)?;
    let manifest = files
        .remove(MANIFEST_FILE)
        .ok_or_else(|| container_err("source directory has no manifest.json"))?;
    files.remove(SIGNATURE_FILE);
    Ok((manifest, files))
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// Build a raw tar.gz from arbitrary (possibly hostile) entries.
    pub fn hostile_archive(entries: &[(&str, EntryType, &[u8], Option<&str>)]) -> Vec<u8> {
        let mut builder = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (path, kind, data, link) in entries {
            let mut header = Header::new_gnu();
            header.set_entry_type(*kind);
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(0);
            // `set_path` rejects `..`; write the raw name bytes to model a hostile archive.
            let name = path.as_bytes();
            header.as_old_mut().name[..name.len()].copy_from_slice(name);
            if let Some(link) = link {
                header.set_link_name(link).unwrap();
            }
            header.set_cksum();
            builder.append(&header, *data).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::hostile_archive;
    use super::*;

    fn sample_files() -> BTreeMap<String, Vec<u8>> {
        let mut files = BTreeMap::new();
        files.insert("web/index.html".to_string(), b"<html></html>".to_vec());
        files.insert("a.txt".to_string(), b"a".to_vec());
        files
    }

    #[test]
    fn encode_is_deterministic_and_round_trips() {
        let first = encode_package(b"{}", Some(b"sig"), &sample_files()).unwrap();
        let second = encode_package(b"{}", Some(b"sig"), &sample_files()).unwrap();
        assert_eq!(first, second);
        let raw = read_package_bytes(&first, &Limits::default()).unwrap();
        assert_eq!(raw.manifest_bytes, b"{}");
        assert_eq!(raw.signature_bytes.as_deref(), Some(&b"sig"[..]));
        assert_eq!(raw.files, sample_files());
        assert_eq!(raw.package_sha256, sha256_hex(&first));
    }

    #[test]
    fn rejects_traversal_absolute_and_odd_paths() {
        for name in ["../evil", "a/../../evil", "/etc/passwd", "a\\b", "a//b"] {
            let archive = hostile_archive(&[
                ("manifest.json", EntryType::Regular, b"{}", None),
                (name, EntryType::Regular, b"x", None),
            ]);
            let error = read_package_bytes(&archive, &Limits::default()).unwrap_err();
            assert_eq!(error.code, "invalid_path", "{name}");
        }
    }

    #[test]
    fn rejects_symlinks_hardlinks_and_special_files() {
        for (kind, code) in [
            (EntryType::Symlink, "link_rejected"),
            (EntryType::Link, "link_rejected"),
            (EntryType::Fifo, "special_file_rejected"),
            (EntryType::Char, "special_file_rejected"),
        ] {
            let archive = hostile_archive(&[
                ("manifest.json", EntryType::Regular, b"{}", None),
                ("web/evil", kind, b"", Some("/etc/passwd")),
            ]);
            assert_eq!(read_package_bytes(&archive, &Limits::default()).unwrap_err().code, code);
        }
    }

    #[test]
    fn rejects_duplicates_file_directory_clashes_and_missing_manifest() {
        let duplicate = hostile_archive(&[
            ("manifest.json", EntryType::Regular, b"{}", None),
            ("a", EntryType::Regular, b"1", None),
            ("a", EntryType::Regular, b"2", None),
        ]);
        assert!(read_package_bytes(&duplicate, &Limits::default()).is_err());
        let clash = hostile_archive(&[
            ("manifest.json", EntryType::Regular, b"{}", None),
            ("a", EntryType::Regular, b"1", None),
            ("a/b", EntryType::Regular, b"2", None),
        ]);
        assert!(read_package_bytes(&clash, &Limits::default()).is_err());
        let none = hostile_archive(&[("a", EntryType::Regular, b"1", None)]);
        assert!(read_package_bytes(&none, &Limits::default()).is_err());
    }

    #[test]
    fn enforces_size_and_entry_limits() {
        let big = vec![7u8; 4096];
        let archive = encode_package(b"{}", None, &BTreeMap::from([("big".to_string(), big.clone())])).unwrap();
        let tight = Limits { max_file_bytes: 1024, ..Limits::default() };
        assert_eq!(read_package_bytes(&archive, &tight).unwrap_err().code, "too_large");
        let tight_total = Limits { max_total_bytes: 2048, ..Limits::default() };
        assert_eq!(read_package_bytes(&archive, &tight_total).unwrap_err().code, "too_large");
        let tiny = Limits { max_compressed_bytes: 10, ..Limits::default() };
        assert_eq!(read_package_bytes(&archive, &tiny).unwrap_err().code, "too_large");
        let few = Limits { max_entries: 1, ..Limits::default() };
        assert_eq!(read_package_bytes(&archive, &few).unwrap_err().code, "too_large");
        // A decompression bomb is cut off by the decoder limit, not memory.
        let bomb = encode_package(b"{}", None, &BTreeMap::from([("z".to_string(), vec![0u8; 8 * 1024 * 1024])])).unwrap();
        assert!(bomb.len() < 64 * 1024);
        let bomb_limits = Limits { max_total_bytes: 1024 * 1024, max_file_bytes: 1024 * 1024, ..Limits::default() };
        assert_eq!(read_package_bytes(&bomb, &bomb_limits).unwrap_err().code, "too_large");
    }

    #[test]
    fn rejects_garbage_input() {
        assert!(read_package_bytes(b"not gzip", &Limits::default()).is_err());
        assert!(read_package_bytes(&[], &Limits::default()).is_err());
    }
}
