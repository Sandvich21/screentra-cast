# Changelog

## [Unreleased]

- Settings: remove the leftover **update test** collapsible on the System page. The Version Manager (check, update, revert) is unchanged.

## [v0.1.13] — 2026-12-06

First stable release since [v0.1.8](https://github.com/Sandvich21/screentra-cast/releases/tag/v0.1.8). Ships the code tested as `v0.1.13-rc.4`.

Full notes: [`docs/release-notes/2026-12-06-0.1.13.md`](docs/release-notes/2026-12-06-0.1.13.md).

This release includes the 0.1.12 add-on work (weather, traffic and camera as first-party add-ons; legacy routes return 410) and the 0.1.13 candidates: offline-first players and font sync (rc.1); the layout editor, data tables, offline forms and kiosk/touch/logrotate fixes (rc.2); in-app server updates that restart themselves and full-SemVer update checks (rc.3); and the Revert/rollback fix plus process uptime (rc.4).

**Upgrade caveats:** servers on `v0.1.13-rc.1` or `rc.2` need one manual `sudo systemctl restart screentra-cast-server` after the first in-app update. Clients installed before commit `85718e4` need a one-time manual installer re-run ([runbook](docs/runbooks/client-before-85718e4-manual-update.md)).

## Earlier releases

- [v0.1.13-rc.4](docs/release-notes/2026-12-06-0.1.13-rc.4.md) — Revert finds the retained previous version; process uptime.
- [v0.1.13-rc.3](docs/release-notes/2026-12-06-0.1.13-rc.3.md) — In-app update restarts by itself; full-SemVer checks.
- [v0.1.13-rc.2](docs/release-notes/2026-12-06-0.1.13-rc.2.md) — Layout editor, data tables, offline forms, kiosk fixes.
- [v0.1.13-rc.1](docs/release-notes/2026-12-05-0.1.13.md) — Offline-first players, font sync, install scripts.
- [v0.1.12-rc.1](docs/release-notes/2026-12-03-0.1.12-legacy-removal.md) — First-party add-ons; legacy weather/traffic/camera routes removed.
- [v0.1.8](https://github.com/Sandvich21/screentra-cast/releases/tag/v0.1.8) — previous stable.
