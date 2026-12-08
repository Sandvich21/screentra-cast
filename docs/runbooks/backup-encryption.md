# Backup encryption (optional, 0.1.17)

Server backups (*Settings → Backups*, `POST /api/backups`) hold the PostgreSQL dump and the whole data directory:
uploads, the token-signing key and other secrets (and, on servers that used the built-in e-sign add-on before 0.1.19, its sealed PDFs and seal key). They are written mode
0600 and stay on the server, but a copy that leaves the server (download, share) is readable by whoever holds it.
Turning on encryption makes new backups AES-256-GCM encrypted files (`*.tar.gz.enc`).

Server *software* backups (signed update bundles, no data) are not affected.

## Turn it on

1. Create a key on the server, owned by the service user and readable only by it:

   ```sh
   sudo -u board sh -c 'umask 077; openssl rand -hex 32 > /home/board/server/backup-encryption.key'
   ```

   The file holds 32 bytes as 64 hex characters (standard base64 also works). The server refuses a key file that
   group or others can read.

2. **Store a copy of the key away from the server** (password manager or offline media). An encrypted backup cannot
   be restored without its key, and the key is not inside the backup.

3. Point the service at it in `/home/board/server/server.env` and restart:

   ```sh
   SCREENTRA_BACKUP_ENCRYPTION_KEY_FILE=/home/board/server/backup-encryption.key
   ```

New backups are now encrypted; the plaintext archive is deleted as soon as the encrypted file is written. If the key
file is missing or unusable, creating a backup fails instead of silently writing plaintext. Existing unencrypted
backups stay as they are and still restore.

## Restore

Restore and upload work the same way. The server recognises encrypted files by their header, decrypts to a private
temporary file in the backup folder, checks and extracts it, and deletes the temporary file before the data directory
is swapped. Restoring an encrypted backup needs the same key configured; a missing key or a different key gives a
clear 400 error and changes nothing.

Restoring on a new server: install, put the key file in place, set `SCREENTRA_BACKUP_ENCRYPTION_KEY_FILE`, restart,
then upload and restore the backup.

## Rotating the key

Point the setting at a new key file and restart. New backups use the new key. Keep the old key for as long as you keep
backups made with it: each file records a key id (first 8 bytes of SHA-256 of the key) and is only accepted with that
key.

## Format

`SCBKENC1` magic, 8-byte key id, 4-byte random nonce prefix, then chunks of up to 1 MiB plaintext. Each chunk is a
4-byte big-endian header (bit 31 marks the last chunk) followed by AES-256-GCM ciphertext and tag. The nonce is the
prefix plus a 64-bit chunk counter. The associated data binds the header, the counter and the last-chunk flag, so
reordered, dropped, truncated or modified chunks are rejected. Implementation: `src/backup_crypto.rs` (ring).
