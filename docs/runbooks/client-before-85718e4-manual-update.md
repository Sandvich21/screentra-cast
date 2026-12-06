# Manually update clients installed before `85718e4`

These steps are for a human operator on each affected device. They are not
performed by automation. Do not use the in-app **update client** action for the
one-time migration: older updater code rejects the server's root-relative
artifact and signature URLs as an origin mismatch.

## Identify an affected client

- The device was installed before commit `85718e4`.
- Its installed version is older than `0.1.13` (`/home/board/.local/share/screentra-client/VERSION`, under the board user's home; this can be overridden with `SCREENTRA_CLIENT_DIR`).
- The dashboard heartbeat reports an older client version, or an update attempt
  fails with an artifact/signature URL-origin rejection.

## Re-run the signed installer once

On the device, use the current server-served signed bundle flow documented in
the README. Set `SERVER_URL` and `CA_CERT` to the trusted server URL and CA file
as described there, then run:

```bash
curl --fail --show-error --location --proto '=https' --tlsv1.2 \
  --cacert "$CA_CERT" \
  -o /tmp/screentra-cast-player-client-bundle-install.sh \
  "$SERVER_URL/install/player-client-bundle-install.sh"
chmod 0755 /tmp/screentra-cast-player-client-bundle-install.sh

sudo env \
  RIPLEY_SERVER_URL="$SERVER_URL" \
  RIPLEY_CA_CERT="$CA_CERT" \
  RIPLEY_MAX_DISPLAYS=1 \
  bash /tmp/screentra-cast-player-client-bundle-install.sh
```

## Verify

- Confirm `/home/board/.local/share/screentra-client/VERSION` (under the board user's home; or the directory set by `SCREENTRA_CLIENT_DIR`) contains `0.1.13`.
- Confirm the dashboard heartbeat reports client version `0.1.13`.
- Confirm the kiosk is still running and displaying normally.

After this one manual install, the client's in-app update path should accept
the server's root-relative artifact and signature URLs.