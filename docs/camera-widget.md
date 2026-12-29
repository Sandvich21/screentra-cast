# Camera widget

The layout editor **Camera** widget has two sources.

## USB camera

Default for new widgets and for every camera widget saved before this source selector existed. Local browser capture stays off until **Enable local browser camera** is checked. Frames stay on the player; they are not uploaded.

## RTSP stream

Choose **RTSP stream** and enter:

- URL: `rtsp://` or `rtsps://` only. Do not put the username or password in the URL.
- Optional username and password
- Transport: **TCP** (default) or **UDP**
- **Muted / no audio** (on by default)

The editor and the server both reject other schemes, credentials embedded in the URL, and unknown transports.

### Secrets

The password is sealed with AES-256-GCM using `$SIGNAGE_DATA_DIR/camera-rtsp.key` (override with `SCREENTRA_CAMERA_RTSP_KEY_FILE`) and stored in `camera_widget_secrets` (migration `0046_camera_widget_rtsp`). Layout JSON keeps `rtsp_password_set` only. After save the editor shows a **saved** placeholder. Leave the password field blank to keep the stored secret.

`GET /api/layouts/{id}/edit` is limited to users who can edit layouts and still never returns the password. Player, preview, and other layout reads omit the RTSP URL, username, and password. Logs and client status must not include the password.

### Playback

Saving an RTSP widget registers a `screentra.camera` camera and sets `addon_camera` so current players use the existing media-ticket MJPEG path. TCP streams use the sandboxed camera relay. UDP streams are decoded by host ffmpeg on the server because that sandbox relay is TCP-only. The camera frame reconnects with backoff and shows a short offline message instead of an error dump.

If `screentra.camera` is disabled, USB widgets keep working and RTSP widgets show a placeholder. An older player that does not understand `source_type: rtsp` also shows a placeholder and does not crash. Existing widgets that already point at a Camera add-on id keep that field until the source is changed.

Back up `camera-rtsp.key` with the database. Without the key, stored RTSP passwords cannot be opened.
