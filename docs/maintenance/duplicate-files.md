# Duplicate files in the repository (audit items 32-33, reviewed for 0.1.17)

## Removed in 0.1.17

| File | Why it was safe to remove |
| --- | --- |
| `static/install/ripley-signage-server-bundle.tar.gz` (10 MB) and its `.json` | A byte-identical copy of `static/install/screentra-cast-installers.tar.gz`. Its only consumer, `ripley-signage-server-bundle-install.sh`, is retired (it exits 64), and `/install/` paths other than the listed open routes need an admin session, so no anonymous client could fetch it anyway. `tools/build-server-bundle.py` now writes `screentra-cast-installers.tar.gz`, and the metadata URLs point there. |
| `static/install/screentra-cast-kiosk@.service` | A stale 599-byte unit (old root kiosk without the current hardening) that nothing references. The player installer embeds its unit from `player-client/static/screentra-cast-kiosk@.service`. |

The retired legacy installer scripts (`ripley-client-install.sh`, `ripley-signage-server-bundle-install.sh`,
`signage-server-install.sh`, ...) stay: they are tiny, and old instructions or bookmarks may still point at them, where
they now explain what to use instead.

## Kept on purpose

| Copies | Why |
| --- | --- |
| `static/install/player-client.sh`, `.sig`, `screentra-cast-client-update.pub` and the same files under `player-client/static/install/` | The player tree is the build output of `player-client/scripts/build-installer.py`; `static/install/` is what the server serves. Release and nightly workflows copy and sign them together, and many tests read one or both. See `docs/runbooks/ci-and-signing-keys.md`. |
| `static/assets/weather/meteocons/**` and `addon-packages/screentra-weather/package/web/meteocons/**` | The built-in weather widget uses the server copy; the add-on package must be self-contained and is hashed and signed as a unit. |
| `static/js/addon-widget-sdk.js`, `addon-packages/screentra-weather/package/web/sdk.js`, `tests/fixtures/addon-widget-src/web/sdk.js` | The same reason: each package or fixture carries its own SDK copy so its digest does not depend on the server tree. |
| `no-layout.html`, `touch-calibration.html`, `weather-icons.js`, `traffic-runtime.js`, `template-sdk.js` pairs | Same name, different content (player-side vs server-side or per-add-on versions); not duplicates. |
