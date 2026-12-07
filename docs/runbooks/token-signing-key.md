# Token-signing key

Admin session tokens, step-up tokens and player capabilities are HMAC-signed by the server.

## Where the key lives

- `$SIGNAGE_DATA_DIR/signing.key` (default `/home/board/data/signing.key`), or the path in
  `SIGNAGE_SIGNING_KEY_FILE`.
- 32 random bytes, base64 (URL-safe, no padding), mode `0600`, owned by the service user.
- Created automatically on the first start of a server that has this change. Nothing has to be
  done at install or upgrade time.
- It is included in backups of the data directory, like the other secrets there; restoring a
  backup restores the key.

Before this change the key was derived from the admin password (unsalted SHA-256). A captured
token allowed offline guessing of the password and the key never changed.

## Upgrading an existing server (migration window)

On the first start after the upgrade the server creates `signing.key` and signs every new token
with it. For `SIGNAGE_LEGACY_TOKEN_GRACE_HOURS` (default `168`, i.e. 7 days, measured from when
`signing.key` was written) it still **accepts** tokens signed with the old password-derived key:

- Players keep working: their current capability (valid for 1 hour) is still accepted, and they
  fetch a new one with their own client credential, which is signed with the new key.
- Admins stay logged in until their session expires (15 minutes by default).

After the window the old key is no longer accepted. Set `SIGNAGE_LEGACY_TOKEN_GRACE_HOURS=0` to
stop accepting it immediately.

If the data directory cannot be written, the server logs an error and uses a temporary random
key: it never signs with the password-derived key again, but sessions and player capabilities are
then re-issued after every restart. Fix the directory permissions.

## Rotating the key

```sh
sudo -u board env SIGNAGE_DATA_DIR=/home/board/data /home/board/server/screentra-cast-server --rotate-signing-key
sudo systemctl restart screentra-cast-server
```

The old key is kept as `signing.key.previous` and accepted for the grace period, so players and
admins are not cut off. Rotate after a suspected leak of the data directory or a backup; to cut
off old tokens at once, delete `signing.key.previous` before restarting.
