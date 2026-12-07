//! Optional encryption for server backups (0.1.17).
//!
//! Off unless `SCREENTRA_BACKUP_ENCRYPTION_KEY_FILE` names a key file. The file holds a 32-byte key written as 64 hex
//! characters or standard base64 (surrounding whitespace ignored) and must not be readable by group or others.
//! Generate one with `openssl rand -hex 32 > backup.key && chmod 600 backup.key` and keep a copy somewhere other than
//! the server: without it an encrypted backup cannot be restored.
//!
//! File format (`*.tar.gz.enc`):
//!
//! ```text
//! magic "SCBKENC1" (8) | key id = first 8 bytes of SHA-256(key) (8) | nonce prefix (4, random)
//! then chunks: u32 BE header (bit 31 = last chunk, low bits = ciphertext length) | AES-256-GCM ciphertext + tag
//! ```
//!
//! Each chunk holds up to 1 MiB of plaintext. Its nonce is the prefix followed by the chunk counter (u64 BE), and the
//! associated data binds the file header, the counter and the last-chunk flag, so chunks cannot be reordered,
//! dropped, or truncated without the decryption failing.

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;

pub const KEY_FILE_ENV: &str = "SCREENTRA_BACKUP_ENCRYPTION_KEY_FILE";
pub const MAGIC: &[u8; 8] = b"SCBKENC1";
pub const ENCRYPTED_SUFFIX: &str = ".enc";
const CHUNK: usize = 1 << 20;
const LAST: u32 = 1 << 31;
const TAG_LEN: usize = 16;

pub struct BackupKey {
    key: [u8; 32],
}

impl BackupKey {
    pub fn from_text(text: &str) -> Result<Self, String> {
        use base64::Engine;
        let t = text.trim();
        let bytes = if t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()) {
            (0..32).map(|i| u8::from_str_radix(&t[i * 2..i * 2 + 2], 16).unwrap()).collect::<Vec<u8>>()
        } else {
            base64::engine::general_purpose::STANDARD.decode(t).map_err(|_| "backup key is not 64 hex characters or base64".to_string())?
        };
        let key: [u8; 32] = bytes.try_into().map_err(|_| "backup key must be 32 bytes".to_string())?;
        Ok(Self { key })
    }

    pub fn id(&self) -> [u8; 8] {
        let d = Sha256::digest(self.key);
        d[..8].try_into().unwrap()
    }

    fn aead(&self) -> LessSafeKey {
        LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &self.key).expect("32-byte key"))
    }
}

/// The configured key, `Ok(None)` when encryption is off.
pub fn configured_key() -> Result<Option<BackupKey>, String> {
    let Some(path) = std::env::var_os(KEY_FILE_ENV).filter(|p| !p.is_empty()) else { return Ok(None) };
    let path = std::path::PathBuf::from(path);
    let meta = std::fs::metadata(&path).map_err(|e| format!("backup key file {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(format!("backup key file {} must not be readable by group or others (chmod 600)", path.display()));
        }
    }
    let _ = meta;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("backup key file {}: {e}", path.display()))?;
    BackupKey::from_text(&text).map(Some)
}

pub fn is_encrypted(path: &Path) -> std::io::Result<bool> {
    let mut f = std::fs::File::open(path)?;
    let mut head = [0u8; 8];
    match f.read_exact(&mut head) {
        Ok(()) => Ok(&head == MAGIC),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

fn aad(header: &[u8; 20], counter: u64, last: bool) -> Vec<u8> {
    let mut a = Vec::with_capacity(29);
    a.extend_from_slice(header);
    a.extend_from_slice(&counter.to_be_bytes());
    a.push(last as u8);
    a
}

fn nonce(prefix: &[u8], counter: u64) -> Nonce {
    let mut n = [0u8; 12];
    n[..4].copy_from_slice(prefix);
    n[4..].copy_from_slice(&counter.to_be_bytes());
    Nonce::assume_unique_for_key(n)
}

/// Fill `buf` as far as possible; returns the bytes read (short only at end of input).
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

pub fn encrypt_stream(key: &BackupKey, mut input: impl Read, mut output: impl Write) -> Result<(), String> {
    let mut header = [0u8; 20];
    header[..8].copy_from_slice(MAGIC);
    header[8..16].copy_from_slice(&key.id());
    SystemRandom::new().fill(&mut header[16..20]).map_err(|_| "random nonce failed".to_string())?;
    output.write_all(&header).map_err(|e| e.to_string())?;
    let aead = key.aead();
    let mut cur = vec![0u8; CHUNK];
    let mut next = vec![0u8; CHUNK];
    let mut cur_len = read_full(&mut input, &mut cur).map_err(|e| e.to_string())?;
    let mut counter = 0u64;
    loop {
        let next_len = if cur_len == CHUNK { read_full(&mut input, &mut next).map_err(|e| e.to_string())? } else { 0 };
        let last = next_len == 0;
        let mut buf = cur[..cur_len].to_vec();
        aead.seal_in_place_append_tag(nonce(&header[16..20], counter), Aad::from(aad(&header, counter, last)), &mut buf)
            .map_err(|_| "encrypt failed".to_string())?;
        let len = buf.len() as u32 | if last { LAST } else { 0 };
        output.write_all(&len.to_be_bytes()).and_then(|_| output.write_all(&buf)).map_err(|e| e.to_string())?;
        if last {
            break;
        }
        std::mem::swap(&mut cur, &mut next);
        cur_len = next_len;
        counter += 1;
    }
    output.flush().map_err(|e| e.to_string())
}

pub fn decrypt_stream(key: &BackupKey, mut input: impl Read, mut output: impl Write) -> Result<(), String> {
    let mut header = [0u8; 20];
    input.read_exact(&mut header).map_err(|_| "not an encrypted backup".to_string())?;
    if &header[..8] != MAGIC {
        return Err("not an encrypted backup".into());
    }
    if header[8..16] != key.id() {
        return Err("this backup was encrypted with a different key".into());
    }
    let aead = key.aead();
    let mut counter = 0u64;
    loop {
        let mut len = [0u8; 4];
        input.read_exact(&mut len).map_err(|_| "encrypted backup is truncated".to_string())?;
        let len = u32::from_be_bytes(len);
        let last = len & LAST != 0;
        let n = (len & !LAST) as usize;
        if !(TAG_LEN..=CHUNK + TAG_LEN).contains(&n) {
            return Err("encrypted backup is corrupt".into());
        }
        let mut buf = vec![0u8; n];
        input.read_exact(&mut buf).map_err(|_| "encrypted backup is truncated".to_string())?;
        let plain = aead
            .open_in_place(nonce(&header[16..20], counter), Aad::from(aad(&header, counter, last)), &mut buf)
            .map_err(|_| "encrypted backup failed authentication (corrupt or tampered)".to_string())?;
        output.write_all(plain).map_err(|e| e.to_string())?;
        if last {
            let mut extra = [0u8; 1];
            if input.read(&mut extra).map_err(|e| e.to_string())? != 0 {
                return Err("encrypted backup has trailing data".into());
            }
            break;
        }
        counter += 1;
    }
    output.flush().map_err(|e| e.to_string())
}

fn private_create(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn file_op(src: &Path, dst: &Path, op: impl FnOnce(std::fs::File, std::io::BufWriter<&std::fs::File>) -> Result<(), String>) -> Result<(), String> {
    let input = std::fs::File::open(src).map_err(|e| format!("open {}: {e}", src.display()))?;
    let out = private_create(dst).map_err(|e| format!("create {}: {e}", dst.display()))?;
    let result = op(input, std::io::BufWriter::new(&out)).and_then(|_| out.sync_all().map_err(|e| e.to_string()));
    if result.is_err() {
        let _ = std::fs::remove_file(dst);
    }
    result
}

/// Encrypt `src` into a new private file `dst`.
pub fn encrypt_file(key: &BackupKey, src: &Path, dst: &Path) -> Result<(), String> {
    file_op(src, dst, |i, o| encrypt_stream(key, std::io::BufReader::new(i), o))
}

/// Decrypt `src` into a new private file `dst`; `dst` is removed if anything fails.
pub fn decrypt_file(key: &BackupKey, src: &Path, dst: &Path) -> Result<(), String> {
    file_op(src, dst, |i, o| decrypt_stream(key, std::io::BufReader::new(i), o))
}

/// Deletes a decrypted temporary copy when dropped.
pub struct TempPlaintext(pub std::path::PathBuf);
impl Drop for TempPlaintext {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(b: u8) -> BackupKey {
        BackupKey { key: [b; 32] }
    }

    fn roundtrip(len: usize) {
        let data: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
        let mut enc = Vec::new();
        encrypt_stream(&key(7), &data[..], &mut enc).unwrap();
        assert_eq!(&enc[..8], MAGIC);
        let mut dec = Vec::new();
        decrypt_stream(&key(7), &enc[..], &mut dec).unwrap();
        assert_eq!(dec, data, "len {len}");
    }

    #[test]
    fn round_trips_empty_small_exact_and_multi_chunk_inputs() {
        for len in [0, 1, 1000, CHUNK - 1, CHUNK, CHUNK + 1, 2 * CHUNK, 2 * CHUNK + 17] {
            roundtrip(len);
        }
    }

    #[test]
    fn rejects_wrong_key_tampering_truncation_and_reordering() {
        let data = vec![5u8; 2 * CHUNK + 10];
        let mut enc = Vec::new();
        encrypt_stream(&key(1), &data[..], &mut enc).unwrap();
        let dec = |bytes: &[u8], k: &BackupKey| decrypt_stream(k, bytes, Vec::new());
        assert!(dec(&enc, &key(2)).unwrap_err().contains("different key"));
        let mut flipped = enc.clone();
        let mid = flipped.len() / 2;
        flipped[mid] ^= 1;
        assert!(dec(&flipped, &key(1)).is_err());
        // Drop the last chunk: the previous chunk is not marked last, so this fails.
        let first_two = 20 + 2 * (4 + CHUNK + TAG_LEN);
        assert!(dec(&enc[..first_two], &key(1)).unwrap_err().contains("truncated"));
        // Mark an inner chunk as last: authentication fails.
        let mut forged = enc[..20 + 4 + CHUNK + TAG_LEN].to_vec();
        forged[20] |= 0x80;
        assert!(dec(&forged, &key(1)).is_err());
        // Swap the first two chunks.
        let c = 4 + CHUNK + TAG_LEN;
        let mut swapped = enc.clone();
        swapped[20..20 + 2 * c].copy_from_slice(&[&enc[20 + c..20 + 2 * c], &enc[20..20 + c]].concat());
        assert!(dec(&swapped, &key(1)).is_err());
        let mut trailing = enc.clone();
        trailing.push(0);
        assert!(dec(&trailing, &key(1)).unwrap_err().contains("trailing"));
    }

    #[test]
    fn parses_hex_and_base64_keys() {
        let hex = "00".repeat(31) + "ff";
        assert_eq!(BackupKey::from_text(&format!("{hex}\n")).unwrap().key[31], 0xff);
        assert!(BackupKey::from_text("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").is_ok());
        assert!(BackupKey::from_text("abcd").is_err());
        assert!(BackupKey::from_text(&"zz".repeat(32)).is_err());
    }
}
