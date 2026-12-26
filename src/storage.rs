//! Media storage abstraction.
//!
//! All media reads and writes go through [`MediaStorage`]. [`LocalFsStorage`]
//! stores files under `$SIGNAGE_DATA_DIR/uploads` and `$SIGNAGE_DATA_DIR/trash`.
//! Later work can add content-hashed names or plug in a NAS/S3/replicated
//! backend without rewriting HTTP handlers.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tower::ServiceExt;

/// Categories that may live under the uploads root.
///
/// User-facing file APIs still apply their own narrower allow-list.
/// `other` is included because trash restore currently maps unknown
/// extensions back to `uploads/other`.
pub const STORAGE_CATEGORIES: &[&str] = &[
    "images",
    "videos",
    "audio",
    "templates",
    "icons",
    "misc",
    "fonts",
    "google-fonts-cache",
    "print-jobs",
    "other",
];

const MAX_STORED_NAME_BYTES: usize = 256;

/// Object stored by [`MediaStorage::put`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredObject {
    pub category: String,
    pub stored_name: String,
    pub sha256: String,
    pub size: u64,
}

/// Metadata for a stored object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaStat {
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub is_file: bool,
}

/// One regular file in a category listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaListEntry {
    pub name: String,
    pub size: u64,
}

/// Directory entry as observed while listing a category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryDirent {
    pub name: String,
    pub is_file: bool,
    pub size: u64,
}

/// One file currently in trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashRecord {
    pub id: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Inclusive byte range for [`MediaStorage::open`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end_inclusive: Option<u64>,
}

/// Bytes returned by [`MediaStorage::open`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedMedia {
    pub stat: MediaStat,
    pub bytes: Vec<u8>,
}

/// Storage failures. Handlers map these onto the existing HTTP errors.
#[derive(Debug)]
pub enum StorageError {
    InvalidPath(String),
    NotFound,
    NotAFile,
    SymlinkRejected,
    Io(io::Error),
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPath(message) => write!(f, "{message}"),
            Self::NotFound => write!(f, "not found"),
            Self::NotAFile => write!(f, "not a regular file"),
            Self::SymlinkRejected => write!(f, "symlink rejected"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<io::Error> for StorageError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::NotFound {
            Self::NotFound
        } else {
            Self::Io(error)
        }
    }
}

/// Backend-independent media storage.
///
/// PR #2 can retarget [`LocalFsStorage`] at `SIGNAGE_DATA_DIR`. PR #3 can
/// wrap this trait with hashed object names and alias lookup. Remote
/// backends implement the same methods with streamed reads.
pub trait MediaStorage: Send + Sync {
    fn put(
        &self,
        category: &str,
        stored_name: &str,
        bytes: &[u8],
    ) -> Result<StoredObject, StorageError>;
    fn open(
        &self,
        category: &str,
        stored_name: &str,
        range: Option<ByteRange>,
    ) -> Result<OpenedMedia, StorageError>;
    fn stat(&self, category: &str, stored_name: &str) -> Result<MediaStat, StorageError>;
    fn exists(&self, category: &str, stored_name: &str) -> bool;
    fn list(&self, category: &str) -> Result<Vec<MediaListEntry>, StorageError>;
    fn scan_category(&self, category: &str) -> Result<Vec<CategoryDirent>, StorageError>;
    fn category_exists(&self, category: &str) -> bool;
    fn ensure_category(&self, category: &str) -> Result<(), StorageError>;
    fn move_to_trash(
        &self,
        category: &str,
        stored_name: &str,
        trash_id: &str,
    ) -> Result<(), StorageError>;
    fn list_trash(&self) -> Result<Vec<TrashRecord>, StorageError>;
    fn scan_trash(&self) -> Result<Vec<TrashRecord>, StorageError>;
    fn scan_trash_dirents(&self) -> Result<Vec<CategoryDirent>, StorageError>;
    fn trash_exists(&self) -> bool;
    fn trash_entry_exists(&self, trash_id: &str) -> bool;
    fn restore_from_trash(
        &self,
        trash_id: &str,
        category: &str,
        original_name: &str,
    ) -> Result<(), StorageError>;
    fn purge_trash_older_than(
        &self,
        cutoff: SystemTime,
        max_entries: usize,
    ) -> Result<usize, StorageError>;
    fn delete(&self, category: &str, stored_name: &str) -> Result<(), StorageError>;
    fn rename_within_category(
        &self,
        category: &str,
        from_name: &str,
        to_name: &str,
    ) -> Result<(), StorageError>;
    fn hard_link(&self, category: &str, from_name: &str, to_name: &str)
        -> Result<(), StorageError>;
    fn read_bounded(
        &self,
        category: &str,
        stored_name: &str,
        maximum_bytes: usize,
    ) -> Result<Vec<u8>, StorageError>;
    fn begin_write(
        &self,
        category: &str,
        temp_name: &str,
    ) -> Result<Box<dyn MediaSink>, StorageError>;
}

/// Streaming writer used by upload handlers.
pub trait MediaSink: Send {
    fn write_chunk(&mut self, chunk: &[u8]) -> Result<(), StorageError>;
    fn flush_sink(&mut self) -> Result<(), StorageError>;
    fn finish(self: Box<Self>) -> Result<u64, StorageError>;
    fn abort(self: Box<Self>);
}

/// Local filesystem backend rooted at an uploads directory and a trash directory.
#[derive(Debug, Clone)]
pub struct LocalFsStorage {
    uploads_root: PathBuf,
    trash_root: PathBuf,
}

/// Resolve `SIGNAGE_DATA_DIR` the same way the rest of the server does.
pub fn signage_data_dir() -> PathBuf {
    std::env::var("SIGNAGE_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/home/board/data"))
}

/// `$SIGNAGE_DATA_DIR/uploads`.
pub fn media_uploads_dir() -> PathBuf {
    signage_data_dir().join("uploads")
}

/// `$SIGNAGE_DATA_DIR/trash`.
pub fn media_trash_dir() -> PathBuf {
    signage_data_dir().join("trash")
}

impl LocalFsStorage {
    /// Legacy working-directory roots: `./uploads` and `./trash`.
    /// Used only as the migration source; runtime storage uses [`Self::from_env`].
    pub fn legacy() -> Self {
        Self {
            uploads_root: PathBuf::from("uploads"),
            trash_root: PathBuf::from("trash"),
        }
    }

    /// Runtime roots under the configured data directory.
    pub fn from_env() -> Self {
        Self::with_roots(media_uploads_dir(), media_trash_dir())
    }

    pub fn with_roots(uploads_root: impl Into<PathBuf>, trash_root: impl Into<PathBuf>) -> Self {
        Self {
            uploads_root: uploads_root.into(),
            trash_root: trash_root.into(),
        }
    }

    pub fn uploads_root(&self) -> &Path {
        &self.uploads_root
    }

    pub fn trash_root(&self) -> &Path {
        &self.trash_root
    }

    fn resolved_root(root: &Path) -> PathBuf {
        if root.is_absolute() {
            root.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(root)
        }
    }

    /// Category directory after the same containment check the old helpers used.
    pub fn contained_category_dir(&self, category: &str) -> Result<PathBuf, StorageError> {
        validate_category(category)?;
        let root = Self::resolved_root(&self.uploads_root);
        let dir = root.join(category);
        if dir.exists() || root.exists() {
            let canonical = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            let canonical_root = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
            if !canonical.starts_with(&canonical_root) {
                return Err(StorageError::InvalidPath(
                    "category escaped uploads root".to_string(),
                ));
            }
        }
        Ok(dir)
    }

    /// Serve `/uploads/...` with the same ServeDir behavior as before:
    /// range requests, `If-Modified-Since`, and directory listings as ServeDir
    /// produces them. Callers still apply nosniff / active-content headers.
    pub async fn serve_uploads(&self, request: Request<Body>) -> Response {
        match tower_http::services::ServeDir::new(Self::resolved_root(&self.uploads_root))
            .oneshot(request)
            .await
        {
            Ok(response) => response.into_response(),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }

    fn object_path(&self, category: &str, stored_name: &str) -> Result<PathBuf, StorageError> {
        validate_category(category)?;
        validate_stored_name(stored_name)?;
        let dir = self.contained_category_dir(category)?;
        Ok(dir.join(stored_name))
    }

    fn trash_path(&self, trash_id: &str) -> Result<PathBuf, StorageError> {
        validate_trash_id(trash_id)?;
        Ok(Self::resolved_root(&self.trash_root).join(trash_id))
    }

    fn reject_symlink(path: &Path) -> Result<fs::Metadata, StorageError> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    Err(StorageError::SymlinkRejected)
                } else {
                    Ok(metadata)
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(StorageError::NotFound),
            Err(error) => Err(StorageError::Io(error)),
        }
    }

    fn open_regular_file(path: &Path) -> Result<(File, fs::Metadata), StorageError> {
        let metadata = Self::reject_symlink(path)?;
        if !metadata.is_file() {
            return Err(StorageError::NotAFile);
        }
        let file = File::open(path)?;
        Ok((file, metadata))
    }

    fn hash_bytes(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }
}

impl LocalFsStorage {
    pub fn put(
        &self,
        category: &str,
        stored_name: &str,
        bytes: &[u8],
    ) -> Result<StoredObject, StorageError> {
        MediaStorage::put(self, category, stored_name, bytes)
    }
    pub fn open(
        &self,
        category: &str,
        stored_name: &str,
        range: Option<ByteRange>,
    ) -> Result<OpenedMedia, StorageError> {
        MediaStorage::open(self, category, stored_name, range)
    }
    pub fn stat(&self, category: &str, stored_name: &str) -> Result<MediaStat, StorageError> {
        MediaStorage::stat(self, category, stored_name)
    }
    pub fn exists(&self, category: &str, stored_name: &str) -> bool {
        MediaStorage::exists(self, category, stored_name)
    }
    pub fn list(&self, category: &str) -> Result<Vec<MediaListEntry>, StorageError> {
        MediaStorage::list(self, category)
    }
    pub fn scan_category(&self, category: &str) -> Result<Vec<CategoryDirent>, StorageError> {
        MediaStorage::scan_category(self, category)
    }
    pub fn category_exists(&self, category: &str) -> bool {
        MediaStorage::category_exists(self, category)
    }
    pub fn ensure_category(&self, category: &str) -> Result<(), StorageError> {
        MediaStorage::ensure_category(self, category)
    }
    pub fn move_to_trash(
        &self,
        category: &str,
        stored_name: &str,
        trash_id: &str,
    ) -> Result<(), StorageError> {
        MediaStorage::move_to_trash(self, category, stored_name, trash_id)
    }
    pub fn list_trash(&self) -> Result<Vec<TrashRecord>, StorageError> {
        MediaStorage::list_trash(self)
    }
    pub fn scan_trash(&self) -> Result<Vec<TrashRecord>, StorageError> {
        MediaStorage::scan_trash(self)
    }
    pub fn scan_trash_dirents(&self) -> Result<Vec<CategoryDirent>, StorageError> {
        MediaStorage::scan_trash_dirents(self)
    }
    pub fn trash_exists(&self) -> bool {
        MediaStorage::trash_exists(self)
    }
    pub fn trash_entry_exists(&self, trash_id: &str) -> bool {
        MediaStorage::trash_entry_exists(self, trash_id)
    }
    pub fn restore_from_trash(
        &self,
        trash_id: &str,
        category: &str,
        original_name: &str,
    ) -> Result<(), StorageError> {
        MediaStorage::restore_from_trash(self, trash_id, category, original_name)
    }
    pub fn purge_trash_older_than(
        &self,
        cutoff: SystemTime,
        max_entries: usize,
    ) -> Result<usize, StorageError> {
        MediaStorage::purge_trash_older_than(self, cutoff, max_entries)
    }
    pub fn delete(&self, category: &str, stored_name: &str) -> Result<(), StorageError> {
        MediaStorage::delete(self, category, stored_name)
    }
    pub fn rename_within_category(
        &self,
        category: &str,
        from_name: &str,
        to_name: &str,
    ) -> Result<(), StorageError> {
        MediaStorage::rename_within_category(self, category, from_name, to_name)
    }
    pub fn hard_link(
        &self,
        category: &str,
        from_name: &str,
        to_name: &str,
    ) -> Result<(), StorageError> {
        MediaStorage::hard_link(self, category, from_name, to_name)
    }
    pub fn read_bounded(
        &self,
        category: &str,
        stored_name: &str,
        maximum_bytes: usize,
    ) -> Result<Vec<u8>, StorageError> {
        MediaStorage::read_bounded(self, category, stored_name, maximum_bytes)
    }
    pub fn begin_write(
        &self,
        category: &str,
        temp_name: &str,
    ) -> Result<Box<dyn MediaSink>, StorageError> {
        MediaStorage::begin_write(self, category, temp_name)
    }
}

impl MediaStorage for LocalFsStorage {
    fn put(
        &self,
        category: &str,
        stored_name: &str,
        bytes: &[u8],
    ) -> Result<StoredObject, StorageError> {
        self.ensure_category(category)?;
        let path = self.object_path(category, stored_name)?;
        if path.exists() {
            let _ = Self::reject_symlink(&path)?;
        }
        fs::write(&path, bytes)?;
        Ok(StoredObject {
            category: category.to_string(),
            stored_name: stored_name.to_string(),
            sha256: Self::hash_bytes(bytes),
            size: bytes.len() as u64,
        })
    }

    fn open(
        &self,
        category: &str,
        stored_name: &str,
        range: Option<ByteRange>,
    ) -> Result<OpenedMedia, StorageError> {
        let path = self.object_path(category, stored_name)?;
        let (mut file, metadata) = Self::open_regular_file(&path)?;
        let size = metadata.len();
        let (start, end_inclusive) = match range {
            None => (0, size.saturating_sub(1)),
            Some(range) => {
                if size == 0 || range.start >= size {
                    return Ok(OpenedMedia {
                        stat: MediaStat {
                            size,
                            modified: metadata.modified().ok(),
                            is_file: true,
                        },
                        bytes: Vec::new(),
                    });
                }
                let end = range.end_inclusive.unwrap_or(size - 1).min(size - 1);
                if end < range.start {
                    (range.start, range.start.saturating_sub(1))
                } else {
                    (range.start, end)
                }
            }
        };
        let length = if size == 0 || end_inclusive < start {
            0
        } else {
            end_inclusive - start + 1
        };
        if start > 0 {
            file.seek(SeekFrom::Start(start))?;
        }
        let mut bytes = vec![0u8; length as usize];
        if length > 0 {
            file.read_exact(&mut bytes)?;
        }
        Ok(OpenedMedia {
            stat: MediaStat {
                size,
                modified: metadata.modified().ok(),
                is_file: true,
            },
            bytes,
        })
    }

    fn stat(&self, category: &str, stored_name: &str) -> Result<MediaStat, StorageError> {
        let path = self.object_path(category, stored_name)?;
        let metadata = Self::reject_symlink(&path)?;
        Ok(MediaStat {
            size: metadata.len(),
            modified: metadata.modified().ok(),
            is_file: metadata.is_file(),
        })
    }

    fn exists(&self, category: &str, stored_name: &str) -> bool {
        self.stat(category, stored_name)
            .map(|stat| stat.is_file)
            .unwrap_or(false)
    }

    fn list(&self, category: &str) -> Result<Vec<MediaListEntry>, StorageError> {
        Ok(self
            .scan_category(category)?
            .into_iter()
            .filter(|entry| entry.is_file)
            .map(|entry| MediaListEntry {
                name: entry.name,
                size: entry.size,
            })
            .collect())
    }

    fn scan_category(&self, category: &str) -> Result<Vec<CategoryDirent>, StorageError> {
        let dir = self.contained_category_dir(category)?;
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut entries = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            let metadata = match fs::symlink_metadata(entry.path()) {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            let is_file = metadata.is_file() && !metadata.file_type().is_symlink();
            entries.push(CategoryDirent {
                name,
                is_file,
                size: if is_file { metadata.len() } else { 0 },
            });
        }
        Ok(entries)
    }

    fn category_exists(&self, category: &str) -> bool {
        self.contained_category_dir(category)
            .map(|dir| dir.exists())
            .unwrap_or(false)
    }

    fn ensure_category(&self, category: &str) -> Result<(), StorageError> {
        let dir = self.contained_category_dir(category)?;
        fs::create_dir_all(&dir)?;
        // Re-check after creation so a raced symlink cannot escape.
        self.contained_category_dir(category)?;
        Ok(())
    }

    fn move_to_trash(
        &self,
        category: &str,
        stored_name: &str,
        trash_id: &str,
    ) -> Result<(), StorageError> {
        let source = self.object_path(category, stored_name)?;
        let metadata = Self::reject_symlink(&source)?;
        if !metadata.is_file() {
            return Err(StorageError::NotAFile);
        }
        let trash_root = Self::resolved_root(&self.trash_root);
        if !trash_root.exists() {
            fs::create_dir_all(&trash_root)?;
        }
        reject_if_symlink_dir(&Self::resolved_root(&self.trash_root))?;
        let dest = self.trash_path(trash_id)?;
        fs::rename(&source, &dest)?;
        Ok(())
    }

    fn list_trash(&self) -> Result<Vec<TrashRecord>, StorageError> {
        self.scan_trash()
    }

    fn scan_trash(&self) -> Result<Vec<TrashRecord>, StorageError> {
        let trash_root = Self::resolved_root(&self.trash_root);
        if !trash_root.exists() {
            return Ok(Vec::new());
        }
        reject_if_symlink_dir(&trash_root)?;
        let mut entries = Vec::new();
        for entry in fs::read_dir(&trash_root)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                continue;
            }
            let id = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("")
                .to_string();
            entries.push(TrashRecord {
                id,
                size: metadata.len(),
                modified: metadata.modified().ok(),
            });
        }
        Ok(entries)
    }

    fn scan_trash_dirents(&self) -> Result<Vec<CategoryDirent>, StorageError> {
        let trash_root = Self::resolved_root(&self.trash_root);
        if !trash_root.exists() {
            return Ok(Vec::new());
        }
        reject_if_symlink_dir(&trash_root)?;
        let mut entries = Vec::new();
        for entry in fs::read_dir(&trash_root)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            let is_file = metadata.is_file() && !metadata.file_type().is_symlink();
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("")
                .to_string();
            entries.push(CategoryDirent {
                name,
                is_file,
                size: if is_file { metadata.len() } else { 0 },
            });
        }
        Ok(entries)
    }

    fn trash_exists(&self) -> bool {
        Self::resolved_root(&self.trash_root).exists()
    }

    fn trash_entry_exists(&self, trash_id: &str) -> bool {
        self.trash_path(trash_id)
            .ok()
            .and_then(|path| fs::symlink_metadata(path).ok())
            .map(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
            .unwrap_or(false)
    }

    fn restore_from_trash(
        &self,
        trash_id: &str,
        category: &str,
        original_name: &str,
    ) -> Result<(), StorageError> {
        let source = self.trash_path(trash_id)?;
        let metadata = Self::reject_symlink(&source)?;
        if !metadata.is_file() {
            return Err(StorageError::NotFound);
        }
        self.ensure_category(category)?;
        let dest = self.object_path(category, original_name)?;
        fs::rename(&source, &dest)?;
        Ok(())
    }

    fn purge_trash_older_than(
        &self,
        cutoff: SystemTime,
        max_entries: usize,
    ) -> Result<usize, StorageError> {
        let trash_root = Self::resolved_root(&self.trash_root);
        if !trash_root.exists() {
            return Ok(0);
        }
        let mut removed = 0usize;
        for entry in fs::read_dir(&trash_root)
            .into_iter()
            .flatten()
            .flatten()
            .take(max_entries)
        {
            let path = entry.path();
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                continue;
            }
            if let Ok(modified) = metadata.modified() {
                if modified < cutoff && fs::remove_file(&path).is_ok() {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    fn delete(&self, category: &str, stored_name: &str) -> Result<(), StorageError> {
        let path = self.object_path(category, stored_name)?;
        let metadata = Self::reject_symlink(&path)?;
        if !metadata.is_file() {
            return Err(StorageError::NotAFile);
        }
        fs::remove_file(&path)?;
        Ok(())
    }

    fn rename_within_category(
        &self,
        category: &str,
        from_name: &str,
        to_name: &str,
    ) -> Result<(), StorageError> {
        let from = self.object_path(category, from_name)?;
        let to = self.object_path(category, to_name)?;
        let metadata = Self::reject_symlink(&from)?;
        if !metadata.is_file() {
            return Err(StorageError::NotAFile);
        }
        if to.exists() {
            let _ = Self::reject_symlink(&to)?;
        }
        fs::rename(&from, &to)?;
        Ok(())
    }

    fn hard_link(
        &self,
        category: &str,
        from_name: &str,
        to_name: &str,
    ) -> Result<(), StorageError> {
        let from = self.object_path(category, from_name)?;
        let to = self.object_path(category, to_name)?;
        let metadata = Self::reject_symlink(&from)?;
        if !metadata.is_file() {
            return Err(StorageError::NotAFile);
        }
        fs::hard_link(&from, &to)?;
        Ok(())
    }

    fn read_bounded(
        &self,
        category: &str,
        stored_name: &str,
        maximum_bytes: usize,
    ) -> Result<Vec<u8>, StorageError> {
        let path = self.object_path(category, stored_name)?;
        let metadata = Self::reject_symlink(&path)?;
        if !metadata.is_file() {
            return Err(StorageError::NotAFile);
        }
        if metadata.len() > maximum_bytes as u64 {
            return Err(StorageError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "file exceeds its bound",
            )));
        }
        let file = File::open(&path)?;
        let mut bytes = Vec::new();
        file.take((maximum_bytes + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > maximum_bytes {
            return Err(StorageError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "file exceeds its bound",
            )));
        }
        Ok(bytes)
    }

    fn begin_write(
        &self,
        category: &str,
        temp_name: &str,
    ) -> Result<Box<dyn MediaSink>, StorageError> {
        self.ensure_category(category)?;
        let path = self.object_path(category, temp_name)?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Box::new(LocalMediaSink {
            path,
            file: Some(file),
            size: 0,
        }))
    }
}

struct LocalMediaSink {
    path: PathBuf,
    file: Option<File>,
    size: u64,
}

impl MediaSink for LocalMediaSink {
    fn write_chunk(&mut self, chunk: &[u8]) -> Result<(), StorageError> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| StorageError::Io(io::Error::other("upload writer already finished")))?;
        file.write_all(chunk)?;
        self.size = self.size.saturating_add(chunk.len() as u64);
        Ok(())
    }

    fn flush_sink(&mut self) -> Result<(), StorageError> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<u64, StorageError> {
        if let Some(mut file) = self.file.take() {
            file.flush()?;
        }
        Ok(self.size)
    }

    fn abort(mut self: Box<Self>) {
        self.file.take();
        let _ = fs::remove_file(&self.path);
    }
}

impl Drop for LocalMediaSink {
    fn drop(&mut self) {
        // Leave the temp file for finish/abort; Drop only closes the handle.
        self.file.take();
    }
}

/// Process-wide media storage rooted at `$SIGNAGE_DATA_DIR`.
///
/// Paths are resolved from the environment on every call so tests (and a
/// restore that rewrites `SIGNAGE_DATA_DIR`) see the current data directory.
pub fn default_storage() -> LocalFsStorage {
    LocalFsStorage::from_env()
}

pub fn validate_category(category: &str) -> Result<(), StorageError> {
    if !STORAGE_CATEGORIES.contains(&category) {
        return Err(StorageError::InvalidPath(format!(
            "Invalid category: {category}"
        )));
    }
    if category.is_empty()
        || category == "."
        || category == ".."
        || category.contains('/')
        || category.contains('\\')
        || category.contains('\0')
    {
        return Err(StorageError::InvalidPath("Invalid category".to_string()));
    }
    Ok(())
}

pub fn validate_stored_name(name: &str) -> Result<(), StorageError> {
    if name.is_empty()
        || name.len() > MAX_STORED_NAME_BYTES
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.chars().any(|c| c.is_control())
    {
        return Err(StorageError::InvalidPath("Invalid filename".to_string()));
    }
    Ok(())
}

fn validate_trash_id(trash_id: &str) -> Result<(), StorageError> {
    if trash_id.is_empty()
        || trash_id.len() > MAX_STORED_NAME_BYTES
        || trash_id.contains("..")
        || Path::new(trash_id)
            .file_name()
            .and_then(|name| name.to_str())
            != Some(trash_id)
        || trash_id.contains('/')
        || trash_id.contains('\\')
        || trash_id.contains('\0')
    {
        return Err(StorageError::InvalidPath("Invalid trash entry".to_string()));
    }
    Ok(())
}

fn reject_if_symlink_dir(path: &Path) -> Result<(), StorageError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(StorageError::SymlinkRejected),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StorageError::Io(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::{Duration, UNIX_EPOCH};

    struct TempRoots {
        root: PathBuf,
        storage: LocalFsStorage,
    }

    impl TempRoots {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("screentra-storage-{}", uuid::Uuid::new_v4()));
            let uploads = root.join("uploads");
            let trash = root.join("trash");
            fs::create_dir_all(&uploads).unwrap();
            fs::create_dir_all(&trash).unwrap();
            Self {
                storage: LocalFsStorage::with_roots(&uploads, &trash),
                root,
            }
        }
    }

    impl Drop for TempRoots {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn put_open_stat_list_and_delete_round_trip() {
        let temp = TempRoots::new();
        let stored = temp
            .storage
            .put("images", "logo.png", b"png-bytes")
            .expect("put");
        assert_eq!(stored.category, "images");
        assert_eq!(stored.stored_name, "logo.png");
        assert_eq!(stored.size, 9);
        assert_eq!(stored.sha256, LocalFsStorage::hash_bytes(b"png-bytes"));

        let opened = temp.storage.open("images", "logo.png", None).expect("open");
        assert_eq!(opened.bytes, b"png-bytes");
        assert_eq!(opened.stat.size, 9);

        let stat = temp.storage.stat("images", "logo.png").expect("stat");
        assert!(stat.is_file);
        assert_eq!(stat.size, 9);

        let listed = temp.storage.list("images").expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "logo.png");
        assert_eq!(listed[0].size, 9);

        temp.storage.delete("images", "logo.png").expect("delete");
        assert!(!temp.storage.exists("images", "logo.png"));
        assert!(matches!(
            temp.storage.open("images", "logo.png", None),
            Err(StorageError::NotFound)
        ));
    }

    #[test]
    fn open_supports_inclusive_range_reads() {
        let temp = TempRoots::new();
        temp.storage
            .put("videos", "clip.mp4", b"abcdefghij")
            .unwrap();
        let ranged = temp
            .storage
            .open(
                "videos",
                "clip.mp4",
                Some(ByteRange {
                    start: 2,
                    end_inclusive: Some(5),
                }),
            )
            .unwrap();
        assert_eq!(ranged.bytes, b"cdef");
        assert_eq!(ranged.stat.size, 10);

        let tail = temp
            .storage
            .open(
                "videos",
                "clip.mp4",
                Some(ByteRange {
                    start: 7,
                    end_inclusive: None,
                }),
            )
            .unwrap();
        assert_eq!(tail.bytes, b"hij");
    }

    #[test]
    fn trash_restore_and_purge_follow_mtime_cutoff() {
        let temp = TempRoots::new();
        temp.storage.put("images", "photo.jpg", b"jpeg").unwrap();
        temp.storage
            .move_to_trash("images", "photo.jpg", "20200101_000000_000000_photo.jpg")
            .unwrap();
        assert!(!temp.storage.exists("images", "photo.jpg"));
        let trash = temp.storage.list_trash().unwrap();
        assert_eq!(trash.len(), 1);
        assert_eq!(trash[0].id, "20200101_000000_000000_photo.jpg");
        assert_eq!(trash[0].size, 4);

        temp.storage
            .restore_from_trash("20200101_000000_000000_photo.jpg", "images", "photo.jpg")
            .unwrap();
        assert_eq!(
            temp.storage
                .open("images", "photo.jpg", None)
                .unwrap()
                .bytes,
            b"jpeg"
        );
        assert!(temp.storage.list_trash().unwrap().is_empty());

        temp.storage.put("misc", "old.bin", b"old").unwrap();
        temp.storage
            .move_to_trash("misc", "old.bin", "19990101_000000_000000_old.bin")
            .unwrap();
        let trash_file = temp
            .storage
            .trash_root()
            .join("19990101_000000_000000_old.bin");
        let old = UNIX_EPOCH + Duration::from_secs(1);
        let times = fs::FileTimes::new().set_modified(old);
        File::open(&trash_file).unwrap().set_times(times).unwrap();

        temp.storage.put("misc", "new.bin", b"new").unwrap();
        temp.storage
            .move_to_trash("misc", "new.bin", "20990101_000000_000000_new.bin")
            .unwrap();

        let removed = temp
            .storage
            .purge_trash_older_than(UNIX_EPOCH + Duration::from_secs(10), 10_000)
            .unwrap();
        assert_eq!(removed, 1);
        let remaining = temp.storage.list_trash().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, "20990101_000000_000000_new.bin");
    }

    #[test]
    fn rejects_path_traversal_in_category_name_and_trash_id() {
        let temp = TempRoots::new();
        for category in ["..", "../etc", "foo/bar", "foo\\bar", "", "."] {
            assert!(
                temp.storage.put(category, "a.png", b"x").is_err(),
                "{category}"
            );
            assert!(temp.storage.list(category).is_err(), "{category}");
        }
        for name in ["..", "../escape.png", "a/b.png", "a\\b.png", "", "ok\0.png"] {
            assert!(
                temp.storage.put("images", name, b"x").is_err(),
                "name {name:?} should be rejected"
            );
        }
        temp.storage.put("images", "safe.png", b"x").unwrap();
        assert!(temp
            .storage
            .move_to_trash("images", "safe.png", "../outside")
            .is_err());
        assert!(temp
            .storage
            .restore_from_trash("..", "images", "safe.png")
            .is_err());
    }

    #[test]
    fn rejects_symlinked_files_and_escaped_category_dirs() {
        let temp = TempRoots::new();
        temp.storage.ensure_category("images").unwrap();
        let outside = temp.root.join("secret.txt");
        fs::write(&outside, b"secret").unwrap();
        let link = temp
            .storage
            .uploads_root()
            .join("images")
            .join("linked.png");
        symlink(&outside, &link).unwrap();

        assert!(matches!(
            temp.storage.open("images", "linked.png", None),
            Err(StorageError::SymlinkRejected)
        ));
        assert!(matches!(
            temp.storage.stat("images", "linked.png"),
            Err(StorageError::SymlinkRejected)
        ));
        assert!(!temp.storage.exists("images", "linked.png"));
        assert!(temp.storage.list("images").unwrap().is_empty());
        assert!(matches!(
            temp.storage.delete("images", "linked.png"),
            Err(StorageError::SymlinkRejected)
        ));

        fs::remove_file(&link).unwrap();
        let escaped = temp.root.join("escaped-images");
        fs::create_dir_all(&escaped).unwrap();
        fs::remove_dir(temp.storage.uploads_root().join("images")).unwrap();
        symlink(&escaped, temp.storage.uploads_root().join("images")).unwrap();
        assert!(temp.storage.ensure_category("images").is_err());
        assert!(temp.storage.put("images", "nope.png", b"x").is_err());
    }

    #[test]
    fn streaming_write_rename_and_hard_link() {
        let temp = TempRoots::new();
        let mut sink = temp.storage.begin_write("videos", ".upload-temp").unwrap();
        sink.write_chunk(b"hello ").unwrap();
        sink.write_chunk(b"world").unwrap();
        sink.flush_sink().unwrap();
        let size = sink.finish().unwrap();
        assert_eq!(size, 11);
        temp.storage
            .rename_within_category("videos", ".upload-temp", "clip.mp4")
            .unwrap();
        assert_eq!(
            temp.storage.open("videos", "clip.mp4", None).unwrap().bytes,
            b"hello world"
        );

        temp.storage.ensure_category("google-fonts-cache").unwrap();
        temp.storage
            .put("google-fonts-cache", "roboto-400-latin.woff2", b"font")
            .unwrap();
        temp.storage
            .hard_link(
                "google-fonts-cache",
                "roboto-400-latin.woff2",
                "roboto-400.woff2",
            )
            .unwrap();
        assert_eq!(
            temp.storage
                .open("google-fonts-cache", "roboto-400.woff2", None)
                .unwrap()
                .bytes,
            b"font"
        );
    }

    #[test]
    fn read_bounded_rejects_oversize_files() {
        let temp = TempRoots::new();
        temp.storage.put("icons", "a.png", b"12345").unwrap();
        assert!(temp.storage.read_bounded("icons", "a.png", 4).is_err());
        assert_eq!(
            temp.storage.read_bounded("icons", "a.png", 5).unwrap(),
            b"12345"
        );
    }

    #[test]
    fn legacy_roots_stay_cwd_relative() {
        let storage = LocalFsStorage::legacy();
        assert_eq!(storage.uploads_root(), Path::new("uploads"));
        assert_eq!(storage.trash_root(), Path::new("trash"));
    }

    #[test]
    fn default_roots_live_under_signage_data_dir() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let data_dir =
            std::env::temp_dir().join(format!("screentra-storage-data-{}", uuid::Uuid::new_v4()));
        let old = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_dir);
        }
        let storage = default_storage();
        let uploads = storage.uploads_root().to_path_buf();
        let trash = storage.trash_root().to_path_buf();
        unsafe {
            match old {
                Some(value) => std::env::set_var("SIGNAGE_DATA_DIR", value),
                None => std::env::remove_var("SIGNAGE_DATA_DIR"),
            }
        }
        assert_eq!(uploads, data_dir.join("uploads"));
        assert_eq!(trash, data_dir.join("trash"));
        let _ = fs::remove_dir_all(&data_dir);
    }
}
