# screentra.traffic — bundled first-party traffic add-on (Phase 4)

The traffic feature formerly built into the core server (`src/traffic.rs`: PennDOT RCRS / public 511PA map, Maryland
CHART, 511NY, Manitoba/Saskatchewan/New Brunswick/Nova Scotia/Newfoundland/PEI/Yukon 511, DriveNWT, Tennessee
SmartWay, Montana/South Dakota/South Carolina Iteris, ALGO Traffic, IDriveArkansas, Nebraska/West Virginia 511,
CTroads, Open511 BC, 26 WZDx feeds, the Google Static Maps snippet; plus the player's traffic card, the template
engine's traffic variables and the closure aging / manual blocking rules) as a v2 add-on.

```
package/              what gets packed (every file is collected by `screentra-addon pack`)
  manifest.json       id screentra.traffic, version == server release (compat min 0.1.12 / max 0.1.18, exclusive; bumped with each core release so servers that already have an older copy replace it on seed)
  wasm/traffic.wasm   provider "feeds" (fuel 2e9, memory 256 MiB, 32 host fetches/call, 120 s, output 1 MiB)
  web/                widget "events": sandboxed frame = SDK + storage bridge + traffic-runtime.js (closure rules)
                      + template-sdk.js (the core template engine) + card.js (the player's default card)
provider/             Rust source of the WASM provider (own workspace + lockfile; never part of the server build)
  src/core.rs         the core's traffic.rs, moved; changes are marked `Phase 4:`
  src/http.rs         reqwest-shaped client over the declared egress channels (batched host fetches)
  src/lib.rs          ABI glue, the `events` / `map` channels, the old api.rs response shapes
gen_channels.py       generates provider/src/channels.json and the manifest's network_egress block (58 channels)
wasm.sha256           checksum of the committed wasm
build.sh              rebuild wasm (+ optional pack)
```

Channels: 58 `network_egress` channels (raw delivery, no redirects, one per upstream URL shape); public provider
channels `events` (lat/lon/radius_miles, cache 30 s) and `map` (lat/lon/category, cache 300 s; image as base64);
`events_publish` `events_latest` (≤50 events summary) readable by `screentra.calendar` only.

Secret slots: `penndot_rcrs` (HTTP basic `user:password`), `ny511_api_key` (query `key`),
`google_maps_static_api_key` (query `key`).  Values live in `<data>/addon-secrets/screentra.traffic/<slot>` (0600).
Until 0.1.12 the old environment variables `PENNDOT_RCRS_USERNAME`/`PENNDOT_RCRS_PASSWORD`,
`TRAFFIC_511NY_API_KEY` and `GOOGLE_MAPS_STATIC_API_KEY` still answer for an empty slot.

## Release

1. `./build.sh` (needs the `wasm32-unknown-unknown` target; build machines only); `wasm.sha256` changes only when
   the provider source or `channels.json` changed.  Edit channels in `gen_channels.py`, never by hand.
2. Bump `version` / `compat` in `package/manifest.json` with the server version.
3. Pack with the **first-party release key** (release machine only):
   `./build.sh --pack /path/to/first-party.key OUT_DIR` → `OUT_DIR/screentra.traffic-<version>.scpkg`.
4. Ship it in `<install dir>/addon-seed/` with the weather bundle.  Seeding enables it and pre-approves its providers.

Test instances use a separate test first-party key added to their own `trust.json`; never the release key.
