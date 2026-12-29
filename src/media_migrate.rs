//! Move legacy working-directory media (`./uploads`, `./trash`) into
//! `$SIGNAGE_DATA_DIR`. Copies are SHA-256 verified. Existing destination
//! files are never silently overwritten. Legacy folders are renamed to
//! `uploads.migrated-<timestamp>` / `trash.migrated-<timestamp>` so a local
//! rollback copy remains. Symlinks are never created at the old paths.

use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const HASH_BUF: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct MediaRootLayout {
    pub legacy_uploads: PathBuf,
    pub legacy_trash: PathBuf,
    pub dest_uploads: PathBuf,
    pub dest_trash: PathBuf,
}

#[derive(Debug, Default)]
pub struct MigrateReport {
    pub dry_run: bool,
    pub reverse: bool,
    pub copied: Vec<String>,
    pub skipped_identical: Vec<String>,
    pub conflicts: Vec<String>,
    pub renamed: Vec<String>,
    pub notes: Vec<String>,
}

impl MigrateReport {
    pub fn has_conflicts(&self) -> bool {
        !self.conflicts.is_empty()
    }

    fn nothing_to_do(&self) -> bool {
        self.copied.is_empty()
            && self.skipped_identical.is_empty()
            && self.conflicts.is_empty()
            && self.renamed.is_empty()
    }
}

impl fmt::Display for MigrateReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mode = match (self.reverse, self.dry_run) {
            (true, true) => "reverse dry-run",
            (true, false) => "reverse",
            (false, true) => "forward dry-run",
            (false, false) => "forward",
        };
        writeln!(f, "media-root migration ({mode})")?;
        if self.nothing_to_do() && self.notes.is_empty() {
            writeln!(f, "nothing to migrate")?;
        }
        for note in &self.notes {
            writeln!(f, "note: {note}")?;
        }
        for path in &self.copied {
            writeln!(f, "copied: {path}")?;
        }
        for path in &self.skipped_identical {
            writeln!(f, "identical, skipped: {path}")?;
        }
        for conflict in &self.conflicts {
            writeln!(f, "conflict: {conflict}")?;
        }
        for path in &self.renamed {
            writeln!(f, "renamed: {path}")?;
        }
        Ok(())
    }
}

pub fn layout_from_env() -> Result<MediaRootLayout, String> {
    let cwd =
        std::env::current_dir().map_err(|error| format!("resolve working directory: {error}"))?;
    Ok(layout_for_roots(&cwd, &crate::storage::signage_data_dir()))
}

pub fn layout_for_roots(install_dir: &Path, data_dir: &Path) -> MediaRootLayout {
    MediaRootLayout {
        legacy_uploads: install_dir.join("uploads"),
        legacy_trash: install_dir.join("trash"),
        dest_uploads: data_dir.join("uploads"),
        dest_trash: data_dir.join("trash"),
    }
}

pub fn ensure_media_roots(data_dir: &Path) -> Result<(), String> {
    for name in ["uploads", "trash"] {
        let path = data_dir.join(name);
        reject_if_symlink(&path)?;
        fs::create_dir_all(&path).map_err(|error| format!("create {}: {error}", path.display()))?;
        reject_if_symlink(&path)?;
    }
    Ok(())
}

pub fn migrate_at_startup() -> Result<(), String> {
    let layout = layout_from_env()?;
    if !legacy_tree_present(&layout.legacy_uploads)? && !legacy_tree_present(&layout.legacy_trash)?
    {
        return Ok(());
    }
    let report = migrate_forward(&layout, false)?;
    if report.has_conflicts() {
        return Err(format!(
            "media root migration found conflicting files and did not overwrite them:\n{report}"
        ));
    }
    if !report.nothing_to_do() {
        log::info!("media root migration completed:\n{report}");
    }
    Ok(())
}

/// After a backup restore, older archives still carry media under the install
/// directory (`app/uploads`, `app/trash`). Move those trees into the data dir.
pub fn migrate_install_media_into_data_dir(
    install_dir: &Path,
    data_dir: &Path,
) -> Result<MigrateReport, String> {
    ensure_media_roots(data_dir)?;
    migrate_forward(&layout_for_roots(install_dir, data_dir), false)
}

pub fn run_cli(dry_run: bool, reverse: bool) -> Result<MigrateReport, String> {
    let data_dir = crate::storage::signage_data_dir();
    if !dry_run {
        fs::create_dir_all(&data_dir)
            .map_err(|error| format!("create data directory {}: {error}", data_dir.display()))?;
        ensure_media_roots(&data_dir)?;
    }
    let layout = layout_from_env()?;
    if reverse {
        migrate_reverse(&layout, dry_run)
    } else {
        migrate_forward(&layout, dry_run)
    }
}

pub fn migrate_forward(layout: &MediaRootLayout, dry_run: bool) -> Result<MigrateReport, String> {
    let mut report = MigrateReport {
        dry_run,
        reverse: false,
        ..MigrateReport::default()
    };
    let timestamp = migration_timestamp();
    migrate_tree(
        &layout.legacy_uploads,
        &layout.dest_uploads,
        "uploads",
        dry_run,
        &timestamp,
        &mut report,
    )?;
    migrate_tree(
        &layout.legacy_trash,
        &layout.dest_trash,
        "trash",
        dry_run,
        &timestamp,
        &mut report,
    )?;
    if report.has_conflicts() {
        report.notes.push(
            "legacy folders were left in place because destination files differed; resolve the conflicts and re-run"
                .to_string(),
        );
        return Ok(report);
    }
    rename_legacy_if_needed(
        &layout.legacy_uploads,
        &layout.dest_uploads,
        "uploads",
        dry_run,
        &timestamp,
        &mut report,
    )?;
    rename_legacy_if_needed(
        &layout.legacy_trash,
        &layout.dest_trash,
        "trash",
        dry_run,
        &timestamp,
        &mut report,
    )?;
    assert_no_legacy_symlink(&layout.legacy_uploads)?;
    assert_no_legacy_symlink(&layout.legacy_trash)?;
    Ok(report)
}

pub fn migrate_reverse(layout: &MediaRootLayout, dry_run: bool) -> Result<MigrateReport, String> {
    let mut report = MigrateReport {
        dry_run,
        reverse: true,
        ..MigrateReport::default()
    };
    let timestamp = migration_timestamp();
    reverse_tree(
        &layout.legacy_uploads,
        &layout.dest_uploads,
        "uploads",
        dry_run,
        &timestamp,
        &mut report,
    )?;
    reverse_tree(
        &layout.legacy_trash,
        &layout.dest_trash,
        "trash",
        dry_run,
        &timestamp,
        &mut report,
    )?;
    assert_no_legacy_symlink(&layout.legacy_uploads)?;
    assert_no_legacy_symlink(&layout.legacy_trash)?;
    Ok(report)
}

fn migrate_tree(
    source: &Path,
    dest: &Path,
    label: &str,
    dry_run: bool,
    timestamp: &str,
    report: &mut MigrateReport,
) -> Result<(), String> {
    if !legacy_tree_present(source)? {
        return Ok(());
    }
    if paths_are_same(source, dest)? {
        report.notes.push(format!(
            "{label}: legacy path is already the data-directory root"
        ));
        return Ok(());
    }
    reject_if_symlink(dest)?;
    if !dry_run {
        fs::create_dir_all(dest).map_err(|error| format!("create {}: {error}", dest.display()))?;
        reject_if_symlink(dest)?;
    }
    copy_tree_verified(source, dest, label, dry_run, timestamp, report)
}

fn reverse_tree(
    legacy: &Path,
    dest: &Path,
    label: &str,
    dry_run: bool,
    timestamp: &str,
    report: &mut MigrateReport,
) -> Result<(), String> {
    let migrated = latest_migrated_dir(legacy)?;
    if legacy_tree_present(legacy)? {
        if migrated.is_some() {
            return Err(format!(
                "cannot reverse {label}: both {} and a migrated copy exist",
                legacy.display()
            ));
        }
        if dest_tree_present(dest)? && !paths_are_same(legacy, dest)? {
            copy_tree_verified(dest, legacy, label, dry_run, timestamp, report)?;
        } else {
            report
                .notes
                .push(format!("{label}: legacy directory already present"));
        }
        return Ok(());
    }

    if let Some(migrated_dir) = migrated {
        if dry_run {
            report.renamed.push(format!(
                "{} -> {}",
                migrated_dir.display(),
                legacy.display()
            ));
        } else {
            fs::rename(&migrated_dir, legacy).map_err(|error| {
                format!(
                    "restore {} to {}: {error}",
                    migrated_dir.display(),
                    legacy.display()
                )
            })?;
            report.renamed.push(format!(
                "{} -> {}",
                migrated_dir.display(),
                legacy.display()
            ));
        }
        if dest_tree_present(dest)? && !paths_are_same(legacy, dest)? {
            // Bring back files written after the forward migration.
            if dry_run {
                report.notes.push(format!(
                    "{label}: would copy post-migration files from {} into {}",
                    dest.display(),
                    legacy.display()
                ));
            } else {
                copy_missing_from_dest(dest, legacy, label, timestamp, report)?;
            }
        }
        return Ok(());
    }

    if dest_tree_present(dest)? {
        if dry_run {
            report.notes.push(format!(
                "{label}: would copy {} to {}",
                dest.display(),
                legacy.display()
            ));
        } else {
            fs::create_dir_all(legacy)
                .map_err(|error| format!("create {}: {error}", legacy.display()))?;
        }
        copy_tree_verified(dest, legacy, label, dry_run, timestamp, report)?;
        return Ok(());
    }

    report.notes.push(format!("{label}: nothing to restore"));
    Ok(())
}

fn copy_missing_from_dest(
    dest: &Path,
    legacy: &Path,
    label: &str,
    timestamp: &str,
    report: &mut MigrateReport,
) -> Result<(), String> {
    copy_tree_verified(dest, legacy, label, false, timestamp, report)
}

fn rename_legacy_if_needed(
    source: &Path,
    dest: &Path,
    _label: &str,
    dry_run: bool,
    timestamp: &str,
    report: &mut MigrateReport,
) -> Result<(), String> {
    if !legacy_tree_present(source)? {
        return Ok(());
    }
    if paths_are_same(source, dest)? {
        return Ok(());
    }
    let renamed = unique_migrated_path(source, timestamp)?;
    if dry_run {
        report
            .renamed
            .push(format!("{} -> {}", source.display(), renamed.display()));
        return Ok(());
    }
    fs::rename(source, &renamed).map_err(|error| {
        format!(
            "rename {} to {}: {error}",
            source.display(),
            renamed.display()
        )
    })?;
    report
        .renamed
        .push(format!("{} -> {}", source.display(), renamed.display()));
    Ok(())
}

fn copy_tree_verified(
    source: &Path,
    dest: &Path,
    label: &str,
    dry_run: bool,
    timestamp: &str,
    report: &mut MigrateReport,
) -> Result<(), String> {
    reject_if_symlink(source)?;
    if !source.is_dir() {
        return Err(format!("{} is not a directory", source.display()));
    }
    copy_tree_inner(source, source, dest, label, dry_run, timestamp, report)
}

fn copy_tree_inner(
    source_root: &Path,
    source: &Path,
    dest: &Path,
    label: &str,
    dry_run: bool,
    timestamp: &str,
    report: &mut MigrateReport,
) -> Result<(), String> {
    let entries =
        fs::read_dir(source).map_err(|error| format!("read {}: {error}", source.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("read {}: {error}", source.display()))?;
        let source_path = entry.path();
        let name = entry.file_name();
        let dest_path = dest.join(&name);
        let metadata = fs::symlink_metadata(&source_path)
            .map_err(|error| format!("inspect {}: {error}", source_path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "refusing to migrate symlink {}",
                source_path.display()
            ));
        }
        let relative = relative_display(source_root, &source_path);
        if metadata.is_dir() {
            if !dry_run {
                reject_if_symlink(&dest_path)?;
                fs::create_dir_all(&dest_path)
                    .map_err(|error| format!("create {}: {error}", dest_path.display()))?;
            }
            copy_tree_inner(
                source_root,
                &source_path,
                &dest_path,
                label,
                dry_run,
                timestamp,
                report,
            )?;
            continue;
        }
        if !metadata.is_file() {
            return Err(format!(
                "refusing to migrate non-file {}",
                source_path.display()
            ));
        }
        copy_file_verified(
            &source_path,
            &dest_path,
            &format!("{label}/{relative}"),
            dry_run,
            timestamp,
            report,
        )?;
    }
    Ok(())
}

fn copy_file_verified(
    source: &Path,
    dest: &Path,
    display: &str,
    dry_run: bool,
    timestamp: &str,
    report: &mut MigrateReport,
) -> Result<(), String> {
    let source_hash = sha256_file(source)?;
    if dest.exists() {
        reject_if_symlink(dest)?;
        if !dest.is_file() {
            return Err(format!(
                "destination {} exists and is not a regular file",
                dest.display()
            ));
        }
        let dest_hash = sha256_file(dest)?;
        if dest_hash == source_hash {
            report.skipped_identical.push(display.to_string());
            return Ok(());
        }
        let conflict_path = conflict_sidecar(dest, timestamp);
        report.conflicts.push(format!(
            "{display} differs from {}; incoming copy preserved as {}",
            dest.display(),
            conflict_path.display()
        ));
        if dry_run {
            return Ok(());
        }
        if conflict_path.exists() {
            let existing_hash = sha256_file(&conflict_path)?;
            if existing_hash == source_hash {
                return Ok(());
            }
            return Err(format!(
                "conflict sidecar {} already exists with different content",
                conflict_path.display()
            ));
        }
        copy_and_verify(source, &conflict_path, &source_hash)?;
        return Ok(());
    }
    if dry_run {
        report.copied.push(display.to_string());
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    copy_and_verify(source, dest, &source_hash)?;
    report.copied.push(display.to_string());
    Ok(())
}

fn copy_and_verify(source: &Path, dest: &Path, expected_hash: &str) -> Result<(), String> {
    let tmp = dest.with_file_name(format!(
        ".{}.migrating",
        dest.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("media")
    ));
    if tmp.exists() {
        fs::remove_file(&tmp).map_err(|error| format!("remove {}: {error}", tmp.display()))?;
    }
    fs::copy(source, &tmp)
        .map_err(|error| format!("copy {} to {}: {error}", source.display(), tmp.display()))?;
    let copied_hash = sha256_file(&tmp)?;
    if copied_hash != expected_hash {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "SHA-256 mismatch copying {}: expected {expected_hash}, got {copied_hash}",
            source.display()
        ));
    }
    fs::rename(&tmp, dest).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        format!("place {}: {error}", dest.display())
    })?;
    let placed_hash = sha256_file(dest)?;
    if placed_hash != expected_hash {
        return Err(format!(
            "SHA-256 mismatch after writing {}: expected {expected_hash}, got {placed_hash}",
            dest.display()
        ));
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    reject_if_symlink(path)?;
    let mut file = File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; HASH_BUF];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn conflict_sidecar(dest: &Path, timestamp: &str) -> PathBuf {
    let mut name = dest
        .file_name()
        .map(|value| value.to_os_string())
        .unwrap_or_default();
    name.push(format!(".conflict-{timestamp}"));
    dest.with_file_name(name)
}

fn migrated_name(source: &Path, timestamp: &str) -> Result<PathBuf, String> {
    let name = source
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| format!("invalid media root {}", source.display()))?;
    Ok(source.with_file_name(format!("{name}.migrated-{timestamp}")))
}

fn unique_migrated_path(source: &Path, timestamp: &str) -> Result<PathBuf, String> {
    let base = migrated_name(source, timestamp)?;
    if !base.exists() {
        return Ok(base);
    }
    for suffix in 2..1000 {
        let candidate = source.with_file_name(format!(
            "{}.migrated-{timestamp}-{suffix}",
            source
                .file_name()
                .and_then(|value| value.to_str())
                .ok_or_else(|| format!("invalid media root {}", source.display()))?
        ));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "cannot find an unused migrated name for {}",
        source.display()
    ))
}

fn latest_migrated_dir(legacy: &Path) -> Result<Option<PathBuf>, String> {
    let parent = legacy.parent().unwrap_or_else(|| Path::new("."));
    let prefix = format!(
        "{}.migrated-",
        legacy
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| format!("invalid media root {}", legacy.display()))?
    );
    let mut matches = Vec::new();
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("read {}: {error}", parent.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|error| format!("read {}: {error}", parent.display()))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(&prefix) {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("inspect {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("migrated path {} is a symlink", path.display()));
        }
        if metadata.is_dir() {
            matches.push(path);
        }
    }
    matches.sort();
    Ok(matches.pop())
}

fn legacy_tree_present(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "{} is a symlink; media roots must be real directories",
            path.display()
        )),
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(format!("{} exists and is not a directory", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("inspect {}: {error}", path.display())),
    }
}

fn dest_tree_present(path: &Path) -> Result<bool, String> {
    legacy_tree_present(path)
}

fn paths_are_same(left: &Path, right: &Path) -> Result<bool, String> {
    let left_canon = canonicalize_existing_or_joined(left)?;
    let right_canon = canonicalize_existing_or_joined(right)?;
    Ok(left_canon == right_canon)
}

fn canonicalize_existing_or_joined(path: &Path) -> Result<PathBuf, String> {
    match fs::canonicalize(path) {
        Ok(canon) => Ok(canon),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if path.is_absolute() {
                Ok(path.to_path_buf())
            } else {
                let cwd = std::env::current_dir()
                    .map_err(|error| format!("resolve working directory: {error}"))?;
                Ok(cwd.join(path))
            }
        }
        Err(error) => Err(format!("canonicalize {}: {error}", path.display())),
    }
}

fn reject_if_symlink(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(format!("{} is a symlink", path.display()))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("inspect {}: {error}", path.display())),
    }
}

fn assert_no_legacy_symlink(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(format!("refusing to leave a symlink at {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn relative_display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn migration_timestamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}{:03}", now.as_secs(), now.subsec_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fixture {
        root: PathBuf,
        install: PathBuf,
        data: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("screentra-media-migrate-{}", uuid::Uuid::new_v4()));
            let install = root.join("install");
            let data = root.join("data");
            fs::create_dir_all(&install).unwrap();
            fs::create_dir_all(&data).unwrap();
            Self {
                root,
                install,
                data,
            }
        }

        fn layout(&self) -> MediaRootLayout {
            layout_for_roots(&self.install, &self.data)
        }

        fn write_legacy(&self, relative: &str, bytes: &[u8]) {
            let path = self.install.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn migrated_dirs(install: &Path, prefix: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in fs::read_dir(install).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(prefix) {
                found.push(entry.path());
            }
        }
        found
    }

    #[test]
    fn forward_migration_copies_verifies_and_renames_without_symlinks() {
        let fixture = Fixture::new();
        fixture.write_legacy("uploads/images/logo.png", b"png-bytes");
        fixture.write_legacy("uploads/print-jobs/job-1.png", b"raster");
        fixture.write_legacy("trash/20260101_000000_old.png", b"trashed");

        let report = migrate_forward(&fixture.layout(), false).expect("migrate");
        assert!(!report.has_conflicts());
        assert_eq!(
            fs::read(fixture.data.join("uploads/images/logo.png")).unwrap(),
            b"png-bytes"
        );
        assert_eq!(
            fs::read(fixture.data.join("uploads/print-jobs/job-1.png")).unwrap(),
            b"raster"
        );
        assert_eq!(
            fs::read(fixture.data.join("trash/20260101_000000_old.png")).unwrap(),
            b"trashed"
        );
        assert_eq!(
            sha256_file(&fixture.data.join("uploads/images/logo.png")).unwrap(),
            sha256_file(
                &migrated_dirs(&fixture.install, "uploads.migrated-")[0].join("images/logo.png")
            )
            .unwrap()
        );
        assert!(!fixture.install.join("uploads").exists());
        assert!(!fixture.install.join("trash").exists());
        assert_eq!(
            migrated_dirs(&fixture.install, "uploads.migrated-").len(),
            1
        );
        assert_eq!(migrated_dirs(&fixture.install, "trash.migrated-").len(), 1);
        assert!(!fixture
            .install
            .join("uploads")
            .symlink_metadata()
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false));
        assert!(fs::symlink_metadata(fixture.install.join("uploads")).is_err());
        assert!(fs::symlink_metadata(fixture.install.join("trash")).is_err());
    }

    #[test]
    fn dry_run_does_not_copy_or_rename() {
        let fixture = Fixture::new();
        fixture.write_legacy("uploads/images/logo.png", b"png-bytes");
        let report = migrate_forward(&fixture.layout(), true).expect("dry-run");
        assert!(report.dry_run);
        assert!(report.copied.iter().any(|path| path.contains("logo.png")));
        assert!(fixture.install.join("uploads/images/logo.png").is_file());
        assert!(!fixture.data.join("uploads/images/logo.png").exists());
        assert!(migrated_dirs(&fixture.install, "uploads.migrated-").is_empty());
    }

    #[test]
    fn identical_destination_is_idempotent() {
        let fixture = Fixture::new();
        fixture.write_legacy("uploads/images/logo.png", b"png-bytes");
        migrate_forward(&fixture.layout(), false).unwrap();
        // Recreate the legacy tree as if an older process wrote it again with the same bytes.
        fixture.write_legacy("uploads/images/logo.png", b"png-bytes");
        let report = migrate_forward(&fixture.layout(), false).unwrap();
        assert!(report
            .skipped_identical
            .iter()
            .any(|path| path.contains("logo.png")));
        assert!(!report.has_conflicts());
        assert_eq!(
            fs::read(fixture.data.join("uploads/images/logo.png")).unwrap(),
            b"png-bytes"
        );
        assert!(!fixture.install.join("uploads").exists());
    }

    #[test]
    fn conflict_does_not_overwrite_destination() {
        let fixture = Fixture::new();
        fixture.write_legacy("uploads/images/logo.png", b"legacy-bytes");
        fs::create_dir_all(fixture.data.join("uploads/images")).unwrap();
        fs::write(fixture.data.join("uploads/images/logo.png"), b"dest-bytes").unwrap();

        let report = migrate_forward(&fixture.layout(), false).unwrap();
        assert!(report.has_conflicts());
        assert_eq!(
            fs::read(fixture.data.join("uploads/images/logo.png")).unwrap(),
            b"dest-bytes"
        );
        let conflict = fs::read_dir(fixture.data.join("uploads/images"))
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.starts_with("logo.png.conflict-"))
                    .unwrap_or(false)
            })
            .expect("conflict sidecar");
        assert_eq!(fs::read(conflict).unwrap(), b"legacy-bytes");
        assert!(fixture.install.join("uploads/images/logo.png").is_file());
        assert!(migrated_dirs(&fixture.install, "uploads.migrated-").is_empty());
    }

    #[test]
    fn reverse_restores_legacy_layout() {
        let fixture = Fixture::new();
        fixture.write_legacy("uploads/images/logo.png", b"png-bytes");
        fixture.write_legacy("trash/old.png", b"trashed");
        migrate_forward(&fixture.layout(), false).unwrap();
        fs::write(
            fixture.data.join("uploads/images/new.png"),
            b"after-migrate",
        )
        .unwrap();

        let report = migrate_reverse(&fixture.layout(), false).unwrap();
        assert!(report.reverse);
        assert_eq!(
            fs::read(fixture.install.join("uploads/images/logo.png")).unwrap(),
            b"png-bytes"
        );
        assert_eq!(
            fs::read(fixture.install.join("uploads/images/new.png")).unwrap(),
            b"after-migrate"
        );
        assert_eq!(
            fs::read(fixture.install.join("trash/old.png")).unwrap(),
            b"trashed"
        );
        assert!(migrated_dirs(&fixture.install, "uploads.migrated-").is_empty());
        assert!(fs::symlink_metadata(fixture.install.join("uploads"))
            .unwrap()
            .file_type()
            .is_dir());
    }

    #[test]
    fn reverse_dry_run_leaves_migrated_folders() {
        let fixture = Fixture::new();
        fixture.write_legacy("uploads/images/logo.png", b"png-bytes");
        migrate_forward(&fixture.layout(), false).unwrap();
        let report = migrate_reverse(&fixture.layout(), true).unwrap();
        assert!(report.dry_run && report.reverse);
        assert!(!fixture.install.join("uploads").exists());
        assert_eq!(
            migrated_dirs(&fixture.install, "uploads.migrated-").len(),
            1
        );
    }

    #[test]
    fn missing_legacy_trees_are_a_noop() {
        let fixture = Fixture::new();
        let report = migrate_forward(&fixture.layout(), false).unwrap();
        assert!(report.nothing_to_do());
        assert!(!fixture.install.join("uploads").exists());
    }

    #[test]
    fn refuses_symlink_legacy_root() {
        let fixture = Fixture::new();
        fs::create_dir_all(fixture.root.join("elsewhere")).unwrap();
        symlink(
            fixture.root.join("elsewhere"),
            fixture.install.join("uploads"),
        )
        .unwrap();
        let error = migrate_forward(&fixture.layout(), false).unwrap_err();
        assert!(error.contains("symlink"), "{error}");
    }

    #[test]
    fn restore_helper_moves_legacy_backup_media() {
        let fixture = Fixture::new();
        fixture.write_legacy("uploads/images/from-backup.png", b"backup-bytes");
        fixture.write_legacy("trash/from-backup.png", b"backup-trash");
        let report = migrate_install_media_into_data_dir(&fixture.install, &fixture.data)
            .expect("restore migrate");
        assert!(!report.has_conflicts());
        assert_eq!(
            fs::read(fixture.data.join("uploads/images/from-backup.png")).unwrap(),
            b"backup-bytes"
        );
        assert_eq!(
            fs::read(fixture.data.join("trash/from-backup.png")).unwrap(),
            b"backup-trash"
        );
        assert!(!fixture.install.join("uploads").exists());
    }
}
