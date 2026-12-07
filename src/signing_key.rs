//! The server's token-signing key.
//!
//! Admin session tokens, step-up tokens and player capabilities are HMAC-signed. The key used to
//! be derived from the admin password (an unsalted SHA-256), so one captured token allowed offline
//! password guessing and the key never changed. It is now 32 random bytes in a 0600 file in the
//! data directory, created on first start.
//!
//! Migration: tokens signed with the old password-derived key (and, after a rotation, with the
//! previous key) are still accepted for a grace period (`SIGNAGE_LEGACY_TOKEN_GRACE_HOURS`,
//! default 168 h, measured from when the current key file was written). Players re-fetch their
//! capability with their own credential well inside that window, so nothing is locked out.
//!
//! Rotation: `screentra-cast --rotate-signing-key` moves the key to `signing.key.previous` and
//! writes a new one; restart the service afterwards.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand_core::{OsRng, RngCore};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const KEY_BYTES: usize = 32;
const DEFAULT_GRACE_HOURS: u64 = 168;

/// Keys for signing (always `current`) and for verification (`current` first, then `accepted`).
#[derive(Clone)]
pub struct SigningKeys {
    pub current: Vec<u8>,
    pub accepted: Vec<Vec<u8>>,
    /// Where the key came from, for the startup log line.
    pub source: String,
}

pub fn key_file_path() -> PathBuf {
    if let Some(path) = std::env::var("SIGNAGE_SIGNING_KEY_FILE").ok().filter(|value| !value.trim().is_empty()) {
        return PathBuf::from(path);
    }
    let data_dir = std::env::var("SIGNAGE_DATA_DIR").unwrap_or_else(|_| "/home/board/data".to_string());
    Path::new(&data_dir).join("signing.key")
}

fn previous_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".previous");
    path.with_file_name(name)
}

fn grace_from_env() -> Duration {
    let hours = std::env::var("SIGNAGE_LEGACY_TOKEN_GRACE_HOURS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_GRACE_HOURS);
    Duration::from_secs(hours.saturating_mul(3600))
}

fn decode_key(text: &str) -> Result<Vec<u8>, String> {
    let key = URL_SAFE_NO_PAD
        .decode(text.trim().as_bytes())
        .map_err(|error| format!("signing key is not valid base64: {error}"))?;
    if key.len() < KEY_BYTES {
        return Err(format!("signing key is too short ({} bytes, need {KEY_BYTES})", key.len()));
    }
    Ok(key)
}

fn read_key(path: &Path) -> Result<Vec<u8>, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.permissions().mode() & 0o077 != 0 {
                log::warn!("signing key {} was readable by other users; setting mode 0600", path.display());
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    let text = std::fs::read_to_string(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    decode_key(&text)
}

/// Write a fresh random key to `path` (mode 0600, never overwriting an existing file).
fn create_key(path: &Path) -> Result<Vec<u8>, String> {
    let mut key = vec![0u8; KEY_BYTES];
    OsRng.fill_bytes(&mut key);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| format!("create {}: {error}", path.display()))?;
    file.write_all(format!("{}\n", URL_SAFE_NO_PAD.encode(&key)).as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|error| format!("write {}: {error}", path.display()))?;
    Ok(key)
}

fn age(path: &Path, now: SystemTime) -> Duration {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .unwrap_or(Duration::ZERO)
}

/// Load the key at `path`, creating it on first start. `legacy` is the old password-derived key.
pub fn load_at(path: &Path, legacy: Vec<u8>, grace: Duration, now: SystemTime) -> Result<SigningKeys, String> {
    let previous = previous_path(path);
    let (current, created) = if path.exists() {
        (read_key(path)?, false)
    } else {
        match create_key(path) {
            Ok(key) => (key, true),
            // Another process created it first.
            Err(_) if path.exists() => (read_key(path)?, false),
            Err(error) => return Err(error),
        }
    };
    if created {
        log::info!("created token-signing key {}", path.display());
    }
    let mut accepted = Vec::new();
    if age(path, now) < grace {
        if previous.exists() {
            match read_key(&previous) {
                Ok(key) => accepted.push(key),
                Err(error) => log::warn!("ignoring previous signing key: {error}"),
            }
        } else {
            // First migration away from the password-derived key.
            accepted.push(legacy);
        }
    }
    Ok(SigningKeys { current, accepted, source: path.display().to_string() })
}

/// Load (or create) the key from the configured location. If the data directory cannot be
/// written, fall back to a random in-memory key: tokens then do not survive a restart, but
/// nothing is ever signed with the password-derived key again.
pub fn load(legacy: Vec<u8>) -> SigningKeys {
    let path = key_file_path();
    match load_at(&path, legacy, grace_from_env(), SystemTime::now()) {
        Ok(keys) => keys,
        Err(error) => {
            log::error!(
                "token-signing key unavailable ({error}); using a temporary key: sessions and player capabilities will be re-issued after each restart"
            );
            let mut current = vec![0u8; KEY_BYTES];
            OsRng.fill_bytes(&mut current);
            SigningKeys { current, accepted: Vec::new(), source: "temporary (in memory)".to_string() }
        }
    }
}

/// `--rotate-signing-key`: keep the current key as `.previous` (accepted for the grace period)
/// and write a new one.
pub fn rotate_at(path: &Path) -> Result<(), String> {
    if path.exists() {
        read_key(path)?;
        std::fs::rename(path, previous_path(path)).map_err(|error| format!("move old key aside: {error}"))?;
    }
    create_key(path).map(|_| ())
}

pub fn rotate() -> Result<PathBuf, String> {
    let path = key_file_path();
    rotate_at(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("screentra-signing-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn first_start_creates_a_private_random_key_and_accepts_the_legacy_key() {
        let dir = temp_dir("create");
        let path = dir.join("signing.key");
        let keys = load_at(&path, b"legacy".to_vec(), Duration::from_secs(3600), SystemTime::now()).unwrap();
        assert_eq!(keys.current.len(), KEY_BYTES);
        assert_ne!(keys.current, b"legacy".to_vec());
        assert_eq!(keys.accepted, vec![b"legacy".to_vec()]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Stable across restarts.
        let again = load_at(&path, b"legacy".to_vec(), Duration::from_secs(3600), SystemTime::now()).unwrap();
        assert_eq!(again.current, keys.current);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn legacy_key_is_dropped_after_the_grace_period() {
        let dir = temp_dir("grace");
        let path = dir.join("signing.key");
        load_at(&path, b"legacy".to_vec(), Duration::from_secs(3600), SystemTime::now()).unwrap();
        let later = SystemTime::now() + Duration::from_secs(7200);
        let keys = load_at(&path, b"legacy".to_vec(), Duration::from_secs(3600), later).unwrap();
        assert!(keys.accepted.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn rotation_keeps_the_previous_key_but_not_the_legacy_one() {
        let dir = temp_dir("rotate");
        let path = dir.join("signing.key");
        let first = load_at(&path, b"legacy".to_vec(), Duration::from_secs(3600), SystemTime::now()).unwrap();
        rotate_at(&path).unwrap();
        let second = load_at(&path, b"legacy".to_vec(), Duration::from_secs(3600), SystemTime::now()).unwrap();
        assert_ne!(second.current, first.current);
        assert_eq!(second.accepted, vec![first.current.clone()]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn short_or_garbled_keys_are_rejected() {
        assert!(decode_key("abc").is_err());
        assert!(decode_key("!!!").is_err());
        assert!(decode_key(&URL_SAFE_NO_PAD.encode([7u8; 32])).is_ok());
    }
}
