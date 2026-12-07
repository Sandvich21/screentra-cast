# screentra.weather — bundled first-party weather add-on (Phase 3)

The weather feature formerly built into the core server (NOAA/NWS forecast, OpenStreetMap Nominatim location
lookup, the weather widget renderers and Meteocons) as a v2 add-on.

```
package/            what gets packed (every file is collected by `screentra-addon pack`)
  manifest.json     id screentra.weather, version == server release (compat min 0.1.12 / max 0.1.18, exclusive; bumped with each core release so servers that already have an older copy replace it on seed)
  wasm/weather.wasm provider "nws" (fuel 60M; a forecast uses ~17.5M)
  web/              widget "forecast": sandboxed frame = SDK + core template engine (template-sdk.js)
                    + classic templates (classic.js) + Meteocons (MIT, see meteocons/LICENSE.txt)
provider/           Rust source of the WASM provider (own workspace + lockfile; never part of the server build)
wasm.sha256         checksum of the committed wasm (reproducible from a clean target dir)
build.sh            rebuild wasm (+ optional pack)
```

Channels: egress `nws_points`, `nws_forecast`, `nws_hourly`, `nws_alerts` (api.weather.gov), `nominatim`
(nominatim.openstreetmap.org); public provider channels `forecast` (cache 300 s) and `lookup` (cache 600 s);
`events_publish` `forecast_latest` readable by `screentra.calendar` only.

## Release

1. `./build.sh` (needs the `wasm32-unknown-unknown` target; build machines only) and check `wasm.sha256` is
   unchanged unless the provider source changed.
2. Bump `version` / `compat` in `package/manifest.json` with the server version (the add-on is pinned to it).
3. Pack with the **first-party release key** (release machine only):
   `./build.sh --pack /path/to/first-party.key OUT_DIR` → `OUT_DIR/screentra.weather-<version>.scpkg`.
4. Ship it in `<install dir>/addon-seed/` (or `SCREENTRA_CAST_ADDON_SEED_DIR`) next to the server and the
   `screentra-addon-host` helper (`SCREENTRA_CAST_ADDON_HOST_BIN`).  On start the server seeds it, enables it and
   pre-approves its providers; both are audit events (`addon.install source=seed`, `addon.approval.grant actor=seed`).

Test instances use a separate test first-party key added to their own `trust.json`; never the release key.
