# Changelog

## [Unreleased]

### Added

- **Printer kind on the printers schema.** Migration `0052_printer_kind` adds `printers.kind` with default `ql`. Existing Brother QL printers, the USB raster print path, and older players stay unchanged. `GET /api/printers` and `GET /api/printers/{id}` now return `kind`. Adding a discovered printer still creates a QL row. The Printers page is unchanged. Office/standard printers are not added or printed in this change.

- **Page and sheet size catalog.** Migration `0053_page_sheet_sizes` adds page and sheet geometry columns on `label_sizes`. The catalog seeds Letter, A4, Avery 5160, and Avery L7160. DK rolls are unchanged. Custom-size validation still caps QL kinds at 62 mm and allows wider page and sheet sizes. Templates → Label groups the size list into DK rolls, Pages, and Sheets. QL printers cannot override to a page or sheet size, and the current QL print path refuses those sizes. Office printing is not in this change.

- **PDF renderer for page and sheet labels.** Page and sheet templates render to a PDF at Letter or A4 size. Sheet labels use the Avery cell geometry and a start index. Color output runs only when the paper allows color and the printer stub reports color support; otherwise the page is greyscale. Preview of a page or sheet template returns a PNG raster of that layout, or a PDF when `format` is `pdf`. The QL 1-bit PNG path is unchanged. No job queue or player change. No migration.

- **Office printer docs, PDF retention, and the 0.1.23 gate note.** `docs/label-printing.md` covers adding an office printer by IP, tying it to one player, sheet labels and the cursor, paper mismatch and scale-to-fit, PDF/PNG retention, and `cups_ready` troubleshooting. Cleanup deletes finished and expired standard-job PDFs with the same retention settings as QL PNGs. The older-player PDF gate stays in place and is removed in 0.1.23. No migration.

- **Editor sheet workflow and standard printer settings.** The label size list keeps DK rolls, Pages, and Sheets, with Letter first among pages and Avery 5160 first among sheets. Sheet templates show the grid and start cell, and the cursor can be reset or moved. Standard printer settings show the tied player, detected capabilities, a paper override, and a color toggle when the printer supports color. Jobs hold when media-ready is not the template page size unless scale-to-fit is on. QL printer settings are unchanged. Migration `0056_printer_color_toggle` adds `printers.print_color`.

- **Standard office print jobs.** Migration `0055_standard_print_jobs` adds PDF job documents, a per-printer sheet cursor, and `standard_job_ttl_seconds` (default 600). Page and sheet labels render through the PDF renderer and go to the printer's tied player, which submits them to a local CUPS queue over driverless IPP Everywhere. Each sheet request prints one label and advances the cursor. Color is used when the printer supports it. Label jobs stay one-sided. DK sizes stay QL-only and page/sheet sizes stay standard-only. QL jobs keep the PNG raster path and the 120 s TTL. Players that only understand `png_base64` are not offered PDF jobs. That version gate is removed in 0.1.23.

- **Office printer discovery and add-by-IP.** Migration `0054_printer_capabilities` stores URI, capabilities, default media, and color/duplex flags. Admins can ask a chosen player to probe a printer IP. The player reads IPP Everywhere attributes (media, color, duplex) and reports them. Optional mDNS stays off unless `SCREENTRA_PRINTER_MDNS` is set. QL USB discovery is unchanged. The server does not probe printer addresses. Office job submit is not in this change.

- **Player CUPS packages and locked-down cupsd.** Debian players and the ISO install `cups`, `cups-client`, `cups-filters`, `cups-filters-core-drivers`, `cups-core-drivers`, and `ipp-usb`. `cupsd` listens on localhost only, the web UI is off, and remote admin is denied. `cups-browsed` is not installed. The Brother QL USB path still uses `usblp` and the existing udev rules. The player heartbeat reports `cups_ready`. Office job submit is not in this change. `avahi-daemon` stays out until mDNS discovery is enabled. No migration.

### Changed

- **Data table is an Interactive widget.** Data table now appears only under **Interactive Widgets**. The **Display only** checkbox stays, so a read-only table can still be added from that menu, including on a normal layout. Existing Data table widgets on normal layouts keep rendering and stay editable in the inspector. This is a palette change only: no migration, and stored widgets keep `widget_type: data-table-display`.

- **Data table Display only.** The layout editor has one **Data table** widget. A **Display only** checkbox keeps the sheet read-only: no cell editing, row selection, or interactive data links. Styling and column options stay, including text color, font size, and font family. The separate **Data-table display** palette item is gone. New tables on a normal layout start with Display only checked; tables added on an interactive layout start editable. Stored widgets keep `widget_type: data-table-display` so current and older players, including the cached renderer, still draw the sheet. Migration `0051_data_table_display_only` sets `display_only` on saved widgets, page templates, layout revisions, and approval snapshots: read-only display widgets become Display only, and interactive tables with `editable: true` stay editable. Older players ignore the new property and keep rendering the existing type.

- **Field lookup is an Interactive widget.** Field lookup only works with other interactive widgets, so it moved from the Widgets palette to Interactive Widgets. Widget type and player behavior are unchanged.

- **Time submenu.** Clock, Date, and Countdown are grouped under **Time** in the Widgets palette. Choosing Time opens a submenu. They remain separate widget types. No data migration and no player change.

- **News Ticker is now Embed → RSS / Atom feed.** The layout editor widget menu and element registry no longer offer a separate News Ticker. Embed keeps Web page and Google Slides and adds **RSS / Atom feed**, stored as `widget_type: webpage` with `web_type: rss`. RSS embeds keep the feed URL, server-side fetch and `news_feeds` cache (`GET /api/news/headlines`), slow/normal/fast scrolling, font, rotation, and an optional custom template through `/news-template.html` with cache seconds. The player renders headlines from the cache and does not iframe the feed URL. Migration `0050_news_widget_to_embed_rss` converts stored `news` widgets, layout revisions, approval snapshots, templates, and widget presets to that Embed/RSS form so saved layouts keep the same ticker. Widget Templates shows **Embed RSS/Atom feed** where it used to say News Ticker. The feed URL stays in `feedUrl` and is not copied onto `url`, so an older player page or the cached offline renderer that still iframes webpage URLs cannot display raw XML. Live displays load `player.html` from this server, so they do not need a client-package update. No long-term compatibility bridge rewrites layouts back to `news`.

- **Approvals nav appears only when approvals are in use.** The Approvals sidebar item and page show when any layout approval setting has **Require approval**, or when a pending approval request exists. Contributor publishes still create requests even with no setting, and those pending requests keep the page visible. `GET /api/me` returns `approvals_enabled` (settings or any pending request) and `approvals_visible` (this signed-in user can use the page: a requiring setting, or a pending request on a layout they can see). Viewers and operators stay off the page. Direct `#approvals` / `?page=approvals` links, and a saved last page of `approvals`, fall back to the Layout Editor when the page is hidden. Saving approval settings, submitting, withdrawing, approving, or rejecting refreshes the nav. The Layout approvals card on System stays available to administrators so approvals can be turned on. No migration.

### Fixed

- **Embed and Date keep their inspector on interactive layouts.** Selecting an Embed widget on an interactive layout showed **Selected: Web Page** and hid Content and Appearance, so Embed type, URL, Feed URL, slide timing, RSS speed/font/template, and aspect ratio were missing. Layout load and save now keep the editor aliases `embed` and `date` after QR/line conversion, while stored widgets still persist as `webpage` and `datetime`. The same alias restore applies on normal layouts. Date widgets keep their Date settings instead of falling through as `datetime`.

- **2D/3D code outline stays with the symbol while scaling.** The layout editor, label/template visual builder, and Templates canvas lock a code widget to the rendered symbol aspect, including the quiet zone. QR and Aztec stay square. Data Matrix uses the encoder’s actual square or rectangular size. Code 128, Code 39, EAN-13, UPC-A, ITF-14, and PDF417 lock to the drawn bars. Resize from any handle keeps that aspect, together with grid snap and label safe-area snap. Changing symbology, text, quiet zone, or logo refits the box, keeping the width and the top-left corner. Existing mismatched boxes show a fitted outline on load and are written only after an edit. Player and print still draw the aspect-preserved symbol inside the saved box.

- **Inspector stays put while a property is edited.** Changing Shape line thickness, or any other inspector field that rebuilds the panel, no longer closes the section being edited, jumps back to Position & Size, or drops scroll and focus. The layout editor, label/template visual builder, and Templates canvas inspector restore the open sections after a re-render of the same selection.
- **2D/3D code center logo fills the knock-out.** The preview sized the image as a percent of the padded white pad, so the logo drew at about 18% of 22% of the symbol. The knock-out is now `logo_size` of the code (default 0.18, cap 0.22), and the image fills that area with a small margin and its aspect ratio kept, in the editor, player, and print raster. QR logos still force ECC H.

- **Converted Line widgets keep a black default color.** Migration `0048_line_widget_to_shape` stored `#ffffff` when a legacy Line had no color, so the label color picker showed white even though the preview still drew black. New conversions write `#000000` when color is missing. Migration `0049_repair_converted_line_color` repairs a converted Shape line only when `label_templates.options_json.legacy_label_snapshot` still shows that widget id as `line`, `divider`, `rule`, or `separator` with no saved color. `0048` left no marker and rewrote layout revisions and approval snapshots, and hall-pass templates and presets have no pre-conversion copy, so those rows are not rewritten. A snapshot that already stored white is left unchanged. Label and hall-pass print draw a line only when the stored color is not white, matching the preview.

- **Label editor shows the full 2D/3D code options.** Templates → Label uses the shared visual builder, whose inspector previously listed only text and binding for a code element. It now shows the same Code type, Color, Background, Transparent background, Error correction, Quiet zone, Center logo, and Logo size controls as the layout editor, with the same 4:1 contrast check, logo-only-on QR/Aztec/Data Matrix rule, logo-forced ECC H, and 0.22 size cap. Color pickers stay visible on labels. Paper color comes from the label-size catalog (`color`); unknown or missing values, QL-800 black rolls such as DK-1201, and DK-2251 (`black_red`, two-color printing still deferred) are treated as monochrome. On those labels the swatches are desaturated, the inspector notes that the label prints in black and white, the canvas preview is grayscale, and contrast is checked on the grayscale values. Center logos stay on the preview and the 1-bit print: the image is converted with the same luma weights and 128 threshold in the editor and in the server raster, hashed `/uploads/images/…` aliases are resolved, and a missing logo fails the render instead of disappearing. Choose opens the same image media library as the Image widget, including upload, and stores the `/uploads/images/…` URL; the URL box remains as a fallback. Layout editor Choose now opens that library for a code element. No migration. The QL raster script is unchanged, so this does not need a client update.

### Changed

- **Line is now Shape in line mode.** The separate Line palette item is gone from layouts, layout pages, labels, hall-pass badges, and print. Dividers use the Shape/Rectangle element with `shape_mode: "line"`. Line mode keeps color, thickness, and horizontal/vertical orientation. Aliases `divider`, `rule`, and `separator` create a Shape in line mode. Migration `0048_line_widget_to_shape` rewrites stored `line` widgets to `rectangle` with `shape_mode: "line"`, keeping color and position. The editor, player, and label/print renderers also convert leftover `line` widgets on load. The player still draws a legacy `widget_type: "line"` payload if conversion is skipped.

### Added

- **Snap to safe area in the label editor.** Templates → Label has a **Snap to safe area** toggle on the label options bar next to paper size, rotation, and monochrome preview. It defaults on. While it is on, dragging or resizing an element snaps that element's edges to the dashed 4% safe-area guides when they come within a few screen pixels, with the threshold scaled by the canvas zoom. Turning it off leaves the existing grid snap unchanged. The choice is stored per template in `options.snap_to_safe_area`; templates saved without the key load with snapping on. The setting is editor-only and does not change preview or print output.

- **Show Emergency page setting.** Administrators can hide the core Emergency nav item and page from **System → Settings** (and from first-run setup). Fresh installs default off; the first upgrade that introduces `show_emergency_page` (migration `0047_show_emergency_page`) defaults on. After the key has a value, later migrations, restarts, re-seeds, and installer steps leave it unchanged. Direct `#emergency` URLs show a disabled-in-Settings message for administrators and not found for other roles. Hiding the page does not stop CAP/NWS feeds, webhooks, active alerts, or player overlays. Settings warns before turning the page off when feeds, webhooks, or an active alert are present. `GET`/`PUT /api/settings` expose the toggle; `PUT` is administrator-only. Emergency APIs keep the same permission checks. Docs: `docs/settings.md`.

- **2D/3D code element.** One printable, label-safe, data-bound element named **2D/3D code** replaces the QR code and Barcode palette items on labels, layouts, layout pages, widget templates, and hall-pass badges. The inspector chooses QR, Data Matrix, Aztec, PDF417, Code 128, Code 39, EAN-13, UPC-A, or ITF-14, validates the payload, and can set foreground/background colors, a transparent background, QR error correction, quiet zone, and a center logo on QR, Aztec, and Data Matrix. Contrast below WCAG 4:1 or identical colors is blocked in the editor and by the API. Light-on-dark QR is allowed with a warning. Label print stays 1-bit black and white. Existing `qr` and `barcode` widgets convert to `code` on load; the server still renders the old types so unsaved labels keep the same raster. Docs: `docs/template-elements.md`.

### Fixed

- **Printer test labels follow the loaded roll and local time.** `POST /api/printers/{id}/test-print` now builds the built-in `label-test-print` template for the media the client reports (`media_width_mm`, `media_length_mm`, `media_type`), falling back to the printer's configured size and then DK-1201. Die-cut labels that are longer than they are wide print landscape (rotation 90), matching the editor. The label uses bold text at or above the current defaults, and shows a title, printer name, detected media and size, and the date and time in the server's local time zone, with a thin border and corner marks. The built-in is versioned with `options.builtin_test_version` and is re-seeded only when the stored copy still matches the previous seed; a user-edited test label is left alone. A printer's `default_template_id` template is never rewritten. Test jobs still render through the normal print path, and a test label sized for the loaded roll does not enter a media-mismatch hold. Label date/time builtins previously formatted UTC, so 14:15 Eastern printed as 19:15. No migration. The QL raster script is unchanged, so this does not need a client update.
- **Printer default template saves on change.** On Printers → Settings, picking a **Default template** immediately `PATCH`es `/api/printers/{id}` with only `{default_template_id}` (`null` for Test label). The settings panel stays open, other unsaved fields stay as edited, a small **Saved** or error note appears next to the select, a failed save restores the previous choice, and a slower earlier response is ignored if the user picks again. **Save printer** still writes the other fields.

### Changed

- **Label editor matches the widget template visual builder.** Editing a label on Templates uses the same visual builder as widget templates (sidebar palette, snap grid, eight resize handles, sectioned inspector, drag-and-drop add). The canvas stays locked to the selected paper size’s printable dots and rotation; size and orientation stay on the toolbar and keep elements proportionally placed. The printable/safe area is shown and elements stay inside it. The saved format is unchanged: percent `x/y/w/h` on the printable-dot canvas, `font_size` in dots, and rotation. Data binding stays an inspector property, and Preview with sample, Monochrome preview, and Restore original stay on the label toolbar.

- **Label text defaults are larger and bold.** New Text elements default to 21 printer dots and bold (was 18 regular). Date/time defaults to 19 dots and bold (was 16 regular). QR and Barcode store the same 21-dot bold text defaults for any caption the inspector may set; the raster still draws the code itself. The editor canvas, server preview, and print now share those defaults. The server previously fell back to 28-dot regular when `font_size` was missing, and the editor fell back to 18-dot regular. A stored `font_size`, `bold`, `font_weight`, or `fontWeight` still wins, and the label inspector keeps Font size and Bold editable. Templates already saved in the database are not rewritten. Elements that omitted size or weight pick up the new defaults on the next preview or print. No migration. The QL raster script and pin mapping are unchanged, so this does not need a client update.

- **Label maker uses template elements only.** Editing a label shows the shared printable palette (Text, Image, Rectangle, Line, 2D/3D code, Date/time). Data-table fields are no longer listed as things to add: bind a field from the element inspector after choosing a **Data source**. Auto-generate is removed from the Templates UI (the API endpoint stays). The legacy Labels page editor is retired; old Labels links open Templates → Label. Existing labels still load, preview, and print through the same raster path.

### Added

- **Print labels from interactive layouts.** The layout editor Data tab can turn on **When submitted, print a label**: enable, label template, this kiosk's printer or a specific printer, and 1–5 copies. Multiple enabled submit triggers all print. A button widget can use the **Print label** action with the same fields; the kiosk prints the record in context (just submitted, lookup, directory, or table selection) through `POST /api/data/print-label`, using the existing player-capability auth, copy clamp, debounce, and kiosk status overlay. The player runtime is served by the server, so this does not need a client package update. Docs: `docs/label-printing.md`.

- **Shared template elements and label binding.** Widget templates, layout-page templates, and the label maker now draw from one element registry with capabilities (`printable` / `labelSafe`, `dataBind`, `live`, and editor modes). The label palette shows only printable elements and no longer has a separate data-table field menu: a Text, QR, or Barcode element binds to a field or built-in from the inspector, with prefix, suffix, and format. New generic **QR code** and **Barcode** (Code 128) elements work in label, layout, and widget-template editors. Existing label templates convert on read (alias types and `label_bindings` move onto element props) and keep the same 1-bit preview/print raster. The original JSON is stored in `options.legacy_label_snapshot` for **Restore original**. Docs: `docs/template-elements.md`.

- **Cloud agent environment.** Checked-in `.cursor/environment.json` plus `rust-toolchain.toml` prepare a Cursor/Grok Build machine to match CI: stable Rust with clippy, PostgreSQL, Node 22, pytest, and the test helpers those jobs use. See the README **Agent environment** section.
- **Camera widget RTSP source.** Layout editor camera properties now choose **USB camera** (existing local capture, default for widgets already on disk) or **RTSP stream**. RTSP widgets take an `rtsp://` or `rtsps://` URL, optional username and password, TCP (default) or UDP transport, and muted/no-audio (default on). The server validates the URL and transport, stores the password as AES-256-GCM ciphertext (`0046_camera_widget_rtsp`, wrapping key `camera-rtsp.key`), and never returns the password after save. Public and player layout reads omit the URL, username, and password. Playback uses the existing `screentra.camera` media-ticket path; UDP is relayed by host ffmpeg because the add-on sandbox is TCP-only. Older players that do not understand the new source show a placeholder. If the camera add-on is disabled, USB widgets behave as before and RTSP widgets stay unavailable. Docs: `docs/camera-widget.md`.
- **Show on Trigger for layout widgets.** Every widget has a **Show on Trigger** properties section, off by default. A time trigger can show or hide the widget on a daily window (including overnight) or for a duration, evaluated on the player in the server time zone. A data-table condition builder compares fields across tables with AND/OR groups and safe sum/count/difference calculations. When both are set, the widget shows only when both allow it. Missing table data keeps the last known state and defaults to shown. Docs: `docs/show-on-trigger.md`.
- **Hall pass add-on (`screentra.hall-pass`).** First-party package, shipped disabled. Adds a Hall Pass dashboard (destinations, capacity, overdue flags, test issue/return) and an **E-Paper Hall Pass** template type for Santek EZ Sign 4.2" 400×300 monochrome badges. PNG preview/download is active; NFC writer hardware is not wired yet. Docs: `docs/hall-pass.md`. Migration `0045_hall_pass`.
- **CAP 1.2 / NWS weather alert poller.** Migration `0044_emergency_cap_feeds` adds `emergency_cap_feeds` and `emergency_cap_area_mappings`, plus `cap_feed_id` on `emergency_alerts`. A background poller runs only on the node that holds `screentra.job.emergency_cap_poller`. Feeds poll NWS GeoJSON or a CAP XML/ATOM URL with conditional GET, timeouts, and exponential backoff. Actual alerts at or above `min_severity` map through area rules (UGC, SAME, FIPS, polygon) onto all clients, selected clients, or site/building tags resolved at trigger time. Alerts reuse `create_alert_record` / `clear_alert_record` with `source=cap` and the CAP identifier as `external_id`. Updates bump the alert version; Cancel and expiry auto-clear when enabled. Administrators manage feeds under `/api/emergency/cap-feeds`; operators and viewers can read status. The Emergency page adds a Weather / CAP feeds section and labels CAP alerts as `CAP: <feed name>`. See `docs/emergency-cap.md`.
- **Layout approval workflow.** Migration `0043_layout_approvals` adds `layout_approval_settings` and `layout_approval_requests`. Approval is required when any matching setting is on: global, the layout folder or an ancestor, or an assigned client/site/building. A contributor publish always queues a request and returns 202. Layout-managers queue only when a setting matches. Admin publishes directly unless `request_approval` is set. A new submit supersedes every pending request for that layout. Layout-managers cannot approve their own request. Approve publishes the submitted snapshot, including `publish_at`/`expires_at`. The admin UI adds an Approvals page, pending badge, editor submit/withdraw controls, and approval settings. See `docs/layout-approvals.md`.
- **Scoped permissions and contributor role.** Migration `0042_user_scopes` adds `user_scopes` and `layouts.created_by`. Admin stays unrestricted. Unscoped layout-manager, operator, and viewer users keep global access. One or more scopes limit those roles to matching clients and displays (client id, site, or building) and to layouts in a scoped folder or used by in-scope displays. The new `contributor` role can upload media and edit in-scope layouts; publish now submits an approval request. `GET /api/me` returns role, scopes, and capabilities. User create/update accept `scopes`. Scope changes are audited. See `docs/scoped-permissions.md`.
- **Emergency webhook trigger.** Migration `0041_emergency_webhooks` adds `emergency_webhooks` and `emergency_webhook_nonces`, plus `external_id` / `webhook_id` on `emergency_alerts`. Administrators manage integrations on the Emergency page. `POST /api/emergency/webhook/{id}` (and `POST /api/emergency/webhook` with `X-Screentra-Webhook-Id`) authenticates HMAC-SHA256 over `timestamp.nonce.raw_body`, rejects stale timestamps, reused nonces, disabled hooks, oversized bodies, and disallowed templates or targets, and rate-limits per webhook and per IP. The same `external_id` is idempotent. Webhook alerts store `source=webhook` and the webhook name. Secrets are AES-256-GCM sealed with `emergency-webhook.key` and shown only at create or rotate. See `docs/emergency-webhooks.md`.
- **Core emergency alerts, player overlay, and status board.** Migration `0040_emergency_alerts` adds `emergency_alerts`, `emergency_alert_targets`, and `emergency_alert_acks`, plus `clients.emergency_capable`. Admins and operators can trigger or clear a manual alert (`source=manual`) for all clients or a selected set; viewers can read. Built-in templates cover Lockdown, Severe Weather, Evacuation, Shelter in Place, and All Clear. The winning active alert is the highest priority, then the most recent. Expired alerts stop being delivered. Register, client config, and display config include `emergency` or `emergency: null`, and an active alert shortens `next_checkin_seconds` to 5–10s. Trigger and clear invalidate caches and `pg_notify`. Players advertise emergency support on register, paint a full-screen overlay (cached layout when available, otherwise a built-in offline template), block kiosk input, persist the overlay across renderer restarts, and POST `/api/clients/{id}/emergency-ack`. The admin Emergency page shows the trigger form, a banner while an alert is active, and per-screen displayed/received/pending/offline/unsupported status.
- **Client media prefetch worker and hashed cache.** Players download `prefetch_assets` in `needed_by` order into `<data dir>/media-cache/<ab>/<sha256>`, resume with HTTP Range, verify SHA-256 before an atomic rename, and keep heartbeats and rendering unblocked. A token bucket applies the quiet-window cap in local time (including windows that cross midnight); a cap of 0 or none is unlimited. The cache defaults to a 2 GB quota with LRU eviction that never drops assets in the current manifest. The cached renderer serves local files through `/media-cache/<sha256>` and falls back to the server URL when a hash is missing. Heartbeats report `prefetch` staging counts; migration `0039_client_prefetch_status` stores them, and the Clients list and client details show staged counts plus cache usage. Older servers without `prefetch_assets` leave the worker idle. The installer and updater create the cache directory; rollback snapshots skip it and never touch identity, tokens, or certificates.
- **Server-side media prefetch manifests.** Each display config now includes optional `prefetch_assets` (`sha256`, `url`, `size`, `needed_by`, `mime`), `prefetch_manifest_version`, lookahead hours, and the global quiet-window policy. The manifest covers the current layout plus images and videos referenced by layouts and layout sets that will be active in the lookahead window (default 24h, clamped to 1–72h), deduped by SHA-256. Players fetch objects at `/media/by-hash/<sha256>` with the same open GET access as `/uploads/`, Range/206 support, ETag equal to the digest, and immutable cache headers. Unknown or non-hex hashes return 404. Settings live in `server_runtime_state` (`prefetch_settings`); schedule, layout, layout-set, and media writes reuse the existing cache invalidation/`pg_notify` paths. The System page edits lookahead and quiet-window caps (defaults 8 Mbps quiet / 2 Mbps normal). Client details show a read-only prefetch summary; staging counts stay unreported until the player cache lands.
- **Client auto-rollback and automatic rollout pause.** The root updater snapshots the last known-good player files (never identity, tokens, server URL, or CA certificates), verifies a successful heartbeat of the new version within a configurable window (default 10 minutes) using a systemd timer that survives reboot, and restores the previous files if the installer or verification fails. `result.json` records `ok`, `verified`, `rolled_back`, versions, reason, and timestamps, and a loop guard stops a second flip if the restored version is also unhealthy. Heartbeats report `last_update_result`; migration `0038_client_update_results` stores it on `clients` and in `client_update_attempts`. A rollback or update failure auto-pauses the active rollout through `pause_rollout`, update-check stops offering the paused release, and the canary health gate treats rolled-back clients as failures. The Clients list, client details, and Rollouts panel show the last update result, auto-pause reason, and rolled-back counts.
- **Client update rings, stored releases, and staged rollouts.** Migration `0037_client_update_rings` adds `clients.update_ring` (`canary` / `stable` / `pinned`, default `stable`), `client_releases`, and `client_rollouts`. Admins can upload a signed installer (pinned-key signature, SHA-256, 16 MiB cap), list or delete unused releases, and serve each release at `/install/releases/{id}/player-client.sh`. `GET /api/clients/{id}/update-check` stays backward compatible: pinned clients get `update_required=false`, canary clients follow the active canary bake, and stable clients join by a deterministic client-id batch plus optional site/building filters. With no rollouts, the previous single served installer is unchanged, including the no-downgrade rule. A locked background tick advances bake and batch state; `pause_rollout` is the hook for later automatic pause. The Clients page shows ring and version, can set rings per client or in bulk, and has a Releases/Rollouts panel for upload, bake countdown, per-ring progress, and pause/resume/promote/cancel. Release, ring, and rollout changes are audited.
- **Remote player diagnostics and cache clearing.** Admins can queue `pull_logs` and `clear_cache` from the Clients panel. Players collect bounded, redacted log tails, upload a gzip bundle to `POST /api/clients/{id}/diagnostics-bundle`, and report bundle id, size, sources, and redaction count through command history. `clear_cache` deletes cached media and browser caches while keeping client identity, tokens, server URLs, and CA certificates, then reloads the player. Migration `0036_client_diagnostics_bundles` stores bundle metadata; admins list and download bundles from the client details panel. Bundles expire after 7 days and are capped per client. Requesting logs, downloading a bundle, and clearing cache are audited.
- **Display watchdog health on the server and dashboard.** Migration `0035_client_display_health` adds nullable `health`, `health_since`, `watchdog_last_recovery`, and `watchdog_reason` plus admin-controlled `watchdog_static` (default false) on `client_displays`. `POST /api/clients/register` persists a valid optional `"watchdog"` report and ignores unknown or malformed entries without rejecting the heartbeat. Older clients that omit the field keep `health = NULL`. Player display config includes `dynamic` and `watchdog_static`; `dynamic` is true for multi-entry layout sets and layouts with video, clocks/tickers, live embeds, or image playlists. Admins can toggle static sign with `PATCH /api/clients/{id}/displays/{index}/watchdog-static`. The Clients panel shows a health pill, last-recovery metadata, a client-row alert when any display is blank or frozen, and a per-display Static sign toggle. Alerts stay on the dashboard.
- **Blank- and frozen-screen display watchdog (client).** Each adopted player samples every enabled physical display every 60 seconds with `grim`, downscales the PNG in-process, and flags near-uniform blank frames plus frozen frames via a 64-bit dHash. Intentionally powered-off or sleeping outputs are skipped, frozen checks stay off unless a display is marked `dynamic` and not `watchdog_static`, and three consecutive bad samples are required before Tier 1 `restart_renderer` (at most two recoveries per hour per display). Heartbeats may include an optional `"watchdog"` object (`displays[]` with `display`, `health`, `since`, `last_recovery_at`, `recoveries_last_hour`, and optional `reason`, plus `updated_at`). Existing servers ignore the field; older clients that omit it keep working. Server persistence and admin health UI land in the following change.
- **Client command history and longer-lived commands.** Migration `0033_client_command_history` adds `client_command_log` while leaving the legacy `client_commands` delivery slot in place. Commands can queue beyond a single pending slot, `update_client` defaults to a 7-day TTL, and optional `ttl_seconds` is bounded to 7 days. Players receive an optional `command_id`, report it back in `last_command_result`, and older clients still correlate by the latest delivered unfinished command. Admins can read `GET /api/clients/{id}/commands` and cancel a queued command with `DELETE /api/clients/{id}/commands/{command_id}` (`manage_clients`, blocked in read-only maintenance). The Clients panel shows a Command History section with status, actor, timestamps, result detail, and Cancel for queued commands.
- **Zero-IP adoption delivers `servers[]` and site tags.** `POST /api/clients/discovered/{client_id}/adopt` accepts optional `site` and `building` with the same trim/blank/64-character rules as `PATCH /api/clients/{id}/site-tags`. The PAKE payload now includes an ordered `servers` list built from the SAN-aware primary URL, with `ClusterHooks` able to supply a site-aware list, falling back to `[primary]`. The player writes `servers.json` and keeps the legacy `server` file as the first entry. Chosen tags are stored on the pending adoption record and written to `clients.site` / `clients.building` on the first authenticated register, without overriding a later admin tag via the register `site` hint. The Adopt dialog on Discovered clients can set Site and Building.
- **Server-initiated PAKE adoption of discovered players.** Admins with `manage_clients` can adopt a discovered player from the Clients page by entering the 6-digit code shown on the device. `POST /api/clients/discovered/{client_id}/adopt` runs the SPAKE2 + ChaCha20-Poly1305 handshake against the player's recorded address, delivers the SAN-matched server URL and Local CA over the encrypted channel, and never sends or requests a client token. `GET /api/clients/discovered` now returns `{clients, ca_sha256}` so the Adopt dialog can show the Local CA fingerprint. Successful adoption records a short-lived pending enrollment; the player's next `POST /api/clients/register` is marked enrolled automatically. Attempts are rate-limited, blocked in read-only maintenance, and written to the audit log.
- **Server discovery of unadopted players.** The LAN discovery listener on UDP 3911 now records `SCREENTRA_CLIENT_ANNOUNCE_V1` datagrams in a bounded in-memory table and still answers `SCREENTRA_CAST_DISCOVER_V1` exactly as before. Admins with `manage_clients` can list active, non-dismissed, not-yet-enrolled players at `GET /api/clients/discovered` and hide a row with `POST /api/clients/discovered/{client_id}/dismiss`. Entries expire 60 seconds after the last announcement. The Clients page shows a Discovered clients list that refreshes only while that panel is open. Adoption of a discovered player is not part of this change.
- **Client UDP announcements and PAKE adoption listener.** While a player is unadopted it broadcasts `SCREENTRA_CLIENT_ANNOUNCE_V1` to UDP port 3911 (configurable) with client id, hostname, adoption port, version, identity-key fingerprint, and a nonce. Announcements never include the 6-digit code or the client auth token. The player also listens on TCP port 3912 (`SCREENTRA_ADOPTION_PORT`) for a SPAKE2 (RFC 9382, edwards25519) handshake keyed by the on-screen code, then receives the server URL and Local CA over ChaCha20-Poly1305. A wrong code fails key confirmation, counts toward the 5-attempt rotation, and writes no files. Successful adoption writes the CA, `server`, and optional `servers.json`, clears adoption state, stops announcing, and closes port 3912. The wire protocol is specified in `docs/protocol/client-adoption-v1.md`. Server-side discovery and adopt APIs are not part of this change.
- **Client unadopted mode and rotating adoption code.** A player can install without a server URL (`--unadopted` or `SCREENTRA_UNADOPTED=1`, or when no URL is given, discovered, or entered). The installer still creates the client ID and auth token, omits the `server` file, and starts a local adoption-code service. That service stores a random 6-digit code in a `0600` state file, rotates it every 15 minutes, and rotates it after 5 failed attempts. The heartbeat waits for `server` or `servers.json` instead of exiting, and the renderer shows a **Waiting for adoption** screen with hostname, client ID, and the code. `/api/status.json` now includes `pairing_code`, so the no-layout page no longer shows `-`. Existing installs that already have a server URL are unchanged. UDP announcements and the TCP adoption listener landed in the following change.
- **Client `site` and `building` tags.** Migration `0032_client_site_tags` adds nullable `clients.site` and `clients.building` plus an index on `site`. Admin `GET /api/clients` and `GET /api/clients/search` include the tags and accept optional `site` / `building` query filters; omitting the filters keeps the previous list shape apart from the new fields. `PATCH /api/clients/{id}/site-tags` sets or clears tags (trimmed, blank stored as unset, length-limited), writes an audit event, and invalidates caches. Read-only maintenance still blocks that write. `POST /api/clients/register` may include an optional `site` hint that fills `clients.site` only when it is still NULL, so an admin-assigned tag is never overwritten. `ClusterHooks::on_checkin_response` now receives `site` and `building` for site-aware routing. The Clients page shows the tags, lets operators edit them, and can filter by site and/or building.
- **Postgres `LISTEN`/`NOTIFY` cache invalidation and override channel.** A dedicated connection outside the pool listens on `screentra_invalidate` and `screentra_override`, reconnects with capped backoff, and clears the local response and token-hash caches after a drop so missed notifications cannot leave stale entries. Writes that already invalidate `ResponseCache` (publish, layout, assignment, schedule, add-on, media-hash, restore) and client credential/token changes emit a compact `pg_notify` payload. Display override set/clear also invalidates cached config and broadcasts to in-process subscribers. `NOTIFY` failures are logged and never fail the committed request; local invalidation still runs immediately if the listener is reconnecting.
- **Postgres advisory locks around scheduled jobs.** Each background writer (schedule runner, destination worker, e-sign monitor, Google Directory sync, maintenance loop, add-on provider scheduler, and auto-update) takes a session-level `pg_try_advisory_lock` on `screentra.job.<name>` using a dedicated connection outside the pool. On a standalone server the lock is free, so every tick still runs after one lightweight round trip. When several nodes share one database, at most one node runs each job. Read-only maintenance still pauses those writers before a lock is taken. Existing in-process mutexes and leases stay in place.
- **Servers list and player HTTPS failover.** Standalone `POST /api/clients/register` now includes `"servers": ["https://..."]` when `SIGNAGE_PUBLIC_URL` or the request origin is a valid player URL, and omits the field otherwise. The list is filled in before `ClusterHooks::on_checkin_response`, so a cluster add-on can reorder, extend, or replace it. Players persist the ordered list in `~/.local/share/screentra-client/servers.json`, keep the shared `server` file as the current URL for the renderer, actor, and local admin UI, fail over over HTTPS with the existing CA checks after `SCREENTRA_FAILOVER_THRESHOLD` consecutive check-in failures (default 3), stick to a working server, and report unreachable URLs in the optional `failed_servers` check-in field. Older clients ignore `"servers"`. Single-server installs keep the previous check-in path.
- **ClusterHooks trait for a future compiled-in HA add-on.** Core now exposes an in-process `ClusterHooks` boundary (same compiled-into-core pattern as the e-sign bridge) with a no-op default. `POST /api/clients/register` notifies `on_heartbeat` on both write-through and buffered check-ins, calls `on_primary_unreachable_report` when the optional `failed_servers` list is non-empty, and lets `on_checkin_response` adjust the JSON body. `set_read_only` / `promote` drive the Phase 1 maintenance flag and `server_runtime_state`. Older clients that omit `failed_servers` keep working unchanged.
- **Player cache policy for add-on channels.** Manifests may set optional `"player_cache": "cacheable" | "live-only"` on the add-on or on a channel (channel overrides add-on). When omitted, data channels with `cache_s` default to `cacheable` and camera / live-media add-ons default to `live-only`, so bundled signed packages need no re-pack. Widget and public descriptors include the resolved field; older players ignore it. The widget host keeps cacheable answers in `localStorage` and may reuse them offline, on a transient error, or on `304`. Live-only answers are never served from that cache without a visible stale marker. The local renderer follows the same policy for weather and traffic.
- **Buffered player heartbeats, token-hash cache, and NAT-friendly client rate limits.** Steady-state `POST /api/clients/register` updates an in-memory `last_seen`/metrics map and skips Postgres until a bulk flush (`SIGNAGE_HEARTBEAT_FLUSH_SECONDS`, default 30s, clamped to 30–60s). First registration, command results, display-list changes, token/enrollment changes, and client metadata changes still write through immediately. Status reads overlay the buffer so the dashboard, display status, and stale-client counts stay current between flushes. Background flushes pause during read-only maintenance without dropping buffered entries; backup and graceful shutdown flush first. Per-client token hashes are cached and invalidated on enrollment, credential change, or deletion. The `clients` rate-limit bucket keys authenticated callers by `client_id` so many players behind one NAT no longer share a single 120/min IP budget.
- **ETag / 304 response caching for player JSON.** `GET /api/clients/{id}/config`, `GET /api/clients/{id}/displays/{index}/config`, `GET /api/layouts/{id}/player`, and add-on `public`/`data` channels now send a strong ETag and answer `If-None-Match` with `304 Not Modified`. Config ETags ignore volatile `server_time` and `next_checkin_seconds`. An in-memory cache (5s TTL, bounded size) skips rebuilding unchanged payloads; writes that change layouts, publishing, assignments, schedules, add-on state, media-hash migration, or backup restore invalidate the matching entries. The heartbeat agent and `player.js` send `If-None-Match` and reuse the cached body on 304. Clients that omit the header still get `200` and the full JSON body.
- **Server-driven player check-in interval.** `POST /api/clients/register`, `GET /api/clients/{id}/config`, and `GET /api/clients/{id}/displays/{index}/config` now include `next_checkin_seconds` (default 30s with ±20% jitter, clamped to the configured min/max). `sync_interval_seconds` stays `30` for older clients. Policy knobs: `SIGNAGE_CHECKIN_BASE_SECONDS`, `SIGNAGE_CHECKIN_MIN_SECONDS`, `SIGNAGE_CHECKIN_MAX_SECONDS`, `SIGNAGE_CHECKIN_BACKOFF_MULTIPLIER`, `SIGNAGE_CHECKIN_BACKOFF`, and the `checkin_policy` key in `server_runtime_state`. Read-only maintenance applies the backoff multiplier (default 2.0). Online/stale thresholds stay at least 90s/300s and scale from the effective interval once it rises above 45s. The player heartbeat uses the server interval when present, otherwise `--interval` with local jitter, and backs off on repeated check-in failures.
- **Consistent backups and cold-standby restore.** `POST /api/backups` pauses writes for the snapshot, writes `data/backup-manifest.json` (server version, schema migrations, media layout, hash-migration state, and media SHA-256 values), and records `consistent_read_only` in the backup metadata. Restore validates the manifest when present, rejects archives whose schema is newer than this binary, checks media hashes, and still accepts older archives with no manifest. Use `screentra-cast --backup-create <dir>` and `screentra-cast --backup-restore <archive> [--dry-run]` with the service stopped or, for create, running. See `docs/runbooks/cold-standby.md`.
- **Read-only maintenance mode.** Admins can put the server in read-only maintenance (`GET /api/system/maintenance`, `POST /api/system/maintenance/read-only`). The desired state is stored in `server_runtime_state` (migration `0031_server_runtime_state`) and restored on restart. While it is on, displays keep playing: `GET`/`HEAD`/`OPTIONS`, player check-in POSTs, and auth login/logout stay available. Admin writes and kiosk submissions (`POST /api/data/submit`, `POST /api/interactive/submit`, `POST /api/data/display/player/update`) return `503` with `Retry-After: 30` and `{"error":"maintenance_read_only","maintenance":true,"read_only":true}`. Background writers pause until the mode is turned off. `GET /api/system/readiness` includes `"read_only"` and still returns `200`. The dashboard shows a banner and a System-page toggle.

### Changed

- **Label maker uses shared elements.** Creating or editing a label uses the same Text, Image, Rectangle, Line, QR, Barcode, and Date/time elements as the other template editors.
- **Media storage abstraction.** Uploads, trash, fonts, the Google Fonts preview cache, and print-job rasters now go through a `MediaStorage` interface with a local filesystem backend. Paths, filenames, HTTP routes, and security checks are unchanged; later releases can move the media root or add other backends without rewriting handlers.
- **Media roots under the data directory.** Uploads and trash now live in `$SIGNAGE_DATA_DIR/uploads` and `$SIGNAGE_DATA_DIR/trash`. Existing `./uploads` and `./trash` trees next to the server are copied there on startup (SHA-256 verified, no silent overwrite, no symlinks) and renamed to `*.migrated-<timestamp>`. Use `screentra-cast --migrate-media-root [--dry-run] [--reverse]` to run or roll back the move. Filenames and `/uploads/...` URLs are unchanged; print-job rows that still store `./uploads/print-jobs/<id>.png` keep resolving.
- **Content-hashed media.** New uploads are stored as `<sha256>.<ext>` (identical content is kept once per category) with aliases so upload responses, file listings, and `/uploads/<category>/<alias>` URLs stay the same. Hashed URLs are served with long-lived immutable cache headers. Fonts, the Google Fonts preview cache, and print-job files keep their existing names. Stop the service and run `screentra-cast --migrate-media-hashes [--dry-run] [--reverse]` to hash existing files, rewrite database references in one transaction, and roll back if needed. Migration `0029_media_objects` adds `media_objects`, `media_aliases`, `media_trash`, and `media_migrations`.
- **Client add-on status in Postgres.** Latest `POST /api/clients/{id}/addons/status` reports now live in `client_addon_status` (migration `0030_client_addon_status`) instead of `$SIGNAGE_DATA_DIR/addon-client-status/*.json`. HTTP routes and JSON shapes are unchanged. On startup, leftover status files are imported once if Postgres has no row yet, then renamed with a `.migrated` suffix so a rollback can still read them. Malformed files are skipped. Signed add-on packages, secrets, keys, e-sign PDFs, certificates, and media stay on disk and remain covered by the existing full backup. See `docs/runbooks/durable-state.md`.

### Fixed

- **Label editor, preview, and QL print now share one layout.** The Templates label canvas stores `x/y/w/h` as percentages of the printable-dot board and `font_size` as printer dots, then scales that board for display. The editor had been drawing every label at a fixed 12 CSS px and ignoring bold, fill, and vertical centering, so printed text looked the wrong size next to the canvas. Rotation 90 still draws on the swapped canvas and rotates once onto the DK-1201 306×991 printer PNG; "Preview with sample" now returns that image in the editor's reading orientation. The player raster mirror from PR #90 is unchanged, so this fix does not need a client update. Legacy raster-identity tests from PR #89 still compare conversion on the printer path and stay byte-identical.
- **Label templates stay out of layout lists.** `GET /api/layouts` omits `kind=label` unless `?include_labels=1` is set. The layout editor no longer auto-opens a recently saved label, lists labels in layout pickers, or opens a label id from the URL or storage. Displays, schedules, and layout sets reject label ids. Label templates remain on `/api/label-templates`.

- **QL-800 raster orientation and pin placement.** The player raster encoder now mirrors each line so image x=0 lands on the last printable pin and the first transmitted bit is the head's right margin, matching the QL-800 raster command reference. DK-1201 pixels occupy transmitted pins 6..311. The media table covers every catalog roll's printable width and right-margin pins. The unsupported `M` compression-mode command is omitted. Players need a client update to pick up `screentra-ql-raster.py`.
- **Label text stored as `content`.** Server preview and print read static widget text from `text`, then `content`, so older saved label widgets still render their words.
- **Templates page editors.** Widget templates keep the native visual builder (pixel canvas, icons, repeats, and snap grid) instead of being replaced by the generic shared canvas. Layout-page and label canvases keep their aspect ratio and fit the stage. Label templates use a printable-dot scaled canvas, keep DK size catalog labels such as DK-1201, apply rotation and size changes immediately, and show text/field inspector controls. Hall-pass template tools stay gated on the disabled-by-default add-on.
- **Legacy `update_client` compatibility.** Pending `update_client` commands omit `command_id` and `expires_at` for players older than `0.1.22-rc.25` so they can still accept a remote upgrade. Remove this one-release bridge in `0.1.23`.
- **CAP poller tests.** Fixture `sent`/`expires` timestamps are computed from `Utc::now()` so the emergency CAP tests stay valid after the original hardcoded `2026-12-28T18:00:00Z` expiry.

## [v0.1.22-rc.38] — 2027-01-01 (pre-release)

Notes: [`docs/release-notes/2027-01-01-0.1.22-rc.38.md`](docs/release-notes/2027-01-01-0.1.22-rc.38.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.37] — 2027-01-01 (pre-release)

Notes: [`docs/release-notes/2027-01-01-0.1.22-rc.37.md`](docs/release-notes/2027-01-01-0.1.22-rc.37.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.36] — 2026-12-31 (pre-release)

Notes: [`docs/release-notes/2026-12-31-0.1.22-rc.36.md`](docs/release-notes/2026-12-31-0.1.22-rc.36.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.35] — 2026-12-31 (pre-release)

Notes: [`docs/release-notes/2026-12-31-0.1.22-rc.35.md`](docs/release-notes/2026-12-31-0.1.22-rc.35.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.34] — 2026-12-31 (pre-release)

Notes: [`docs/release-notes/2026-12-31-0.1.22-rc.34.md`](docs/release-notes/2026-12-31-0.1.22-rc.34.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.33] — 2026-12-31 (pre-release)

Notes: [`docs/release-notes/2026-12-31-0.1.22-rc.33.md`](docs/release-notes/2026-12-31-0.1.22-rc.33.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.32] — 2026-12-30 (pre-release)

Notes: [`docs/release-notes/2026-12-30-0.1.22-rc.32.md`](docs/release-notes/2026-12-30-0.1.22-rc.32.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.31] — 2026-12-30 (pre-release)

Notes: [`docs/release-notes/2026-12-30-0.1.22-rc.31.md`](docs/release-notes/2026-12-30-0.1.22-rc.31.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.30] — 2026-12-30 (pre-release)

Notes: [`docs/release-notes/2026-12-30-0.1.22-rc.30.md`](docs/release-notes/2026-12-30-0.1.22-rc.30.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.29] — 2026-12-30 (pre-release)

Notes: [`docs/release-notes/2026-12-30-0.1.22-rc.29.md`](docs/release-notes/2026-12-30-0.1.22-rc.29.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.28] — 2026-12-30 (pre-release)

Notes: [`docs/release-notes/2026-12-30-0.1.22-rc.28.md`](docs/release-notes/2026-12-30-0.1.22-rc.28.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.27] — 2026-12-29 (pre-release)

Notes: [`docs/release-notes/2026-12-29-0.1.22-rc.27.md`](docs/release-notes/2026-12-29-0.1.22-rc.27.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.26] — 2026-12-29 (pre-release)

Notes: [`docs/release-notes/2026-12-29-0.1.22-rc.26.md`](docs/release-notes/2026-12-29-0.1.22-rc.26.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.25] — 2026-12-28 (pre-release)

Notes: [`docs/release-notes/2026-12-28-0.1.22-rc.25.md`](docs/release-notes/2026-12-28-0.1.22-rc.25.md). Not the latest stable release; `v0.1.20` is.

## [v0.1.22-rc.24] — 2026-12-25 (pre-release)

Notes: [`docs/release-notes/2026-12-25-0.1.22-rc.24.md`](docs/release-notes/2026-12-25-0.1.22-rc.24.md). Not the latest stable release; `v0.1.20` is.

### Changed

- **Google Workspace moved into System.** Directory sync, the service-account key, saved Google sign-in details, and connection status now live in a **Google Workspace** section on the System page. The standalone Google Workspace sidebar item is gone. `#google-directory`, `#google-workspace`, `page=google-directory`, and `page=google-workspace` still open System on that section.
- **Printers label sizes.** The Label sizes list on the Printers page is a collapsible menu, closed by default, so the full size table stays off the page until it is opened.

## [v0.1.22-rc.23] — 2026-12-23 (pre-release)

Notes: [`docs/release-notes/2026-12-23-0.1.22-rc.23.md`](docs/release-notes/2026-12-23-0.1.22-rc.23.md). Not the latest stable release; `v0.1.20` is.

### Added

- **Templates page.** The sidebar item **Widget Templates** is now **Templates**. One page lists widget, layout page, and label templates with All / Widget / Layout Page / Label tabs, search, and a **+ New** menu. Label templates open on the shared central editing canvas. The separate Labels sidebar item is gone; `#labels` and `page=labels` still open Templates on the Label tab.
- **Layout page templates.** Saved in the existing `templates` table (migration `0028_page_templates`). **Save layout as template** and **Create layout from template** keep widgets, styling, and page settings, and clear live table/field bindings, print triggers, e-sign bindings, and directory-row match/update targets so a new layout does not write to an existing table or fire a print trigger.

### Fixed

- **Label widget geometry.** `GET /api/label-templates/{id}` and preview now read `widgets.x/y/w/h` (`double precision`) instead of treating those columns as text, which previously collapsed every widget to `(0, 0)` size `0×0`.
- **QL-800 discovery.** The client printer helper reports one physical printer with its USB serial when `/dev/usb/lp*` and sysfs both see the same device.
- **Media type.** Status parsing accepts Brother `0x0A`/`0x0B` as well as `0x4A`/`0x4B`. Live QL-800 status bytes were not re-captured in this change.

## [v0.1.22-rc.22] — 2026-12-23 (pre-release)

Notes: [`docs/release-notes/2026-12-23-0.1.22-rc.22.md`](docs/release-notes/2026-12-23-0.1.22-rc.22.md). Not the latest stable release; `v0.1.20` is.

### Added

- **QL-800 label printing (PR #42).** The server renders labels as 1-bit PNGs at 300 dpi with bundled DejaVu Sans fonts and queues them in a dedicated `print_jobs` queue. A form submit saves the record first, then enqueues printing. If the target printer is on the submitting client, that client prints locally; otherwise the server sends the job to the printer's client.
- **Printers page (PR #42).** Admins can scan online clients, add discovered USB printers, search and group printers, override the roll, set auto-cut, send a test print, add custom sizes, and set job retention.
- **Labels customizer (PR #42).** Label templates reuse the layout editor's geometry and snapping, pull data-table fields through separate `label_bindings`, can auto-generate a layout, and preview the server-rendered PNG.
- **Client printer helper (PR #42).** The player client installer now installs `screentra-client-printer` with the QL raster encoder, the `99-screentra-ql-printer.rules` udev rule, and the `screentra-client-printer.service` systemd unit.
- **Migrations (PR #42).** Additive migrations `0024_label_sizes`, `0025_printers`, `0026_label_templates` (adds `layouts.kind`, defaulting existing layouts to signage or interactive), and `0027_print_triggers_jobs`.

## [v0.1.22-rc.21] — 2026-12-23 (pre-release)

Notes: [`docs/release-notes/2026-12-23-0.1.22-rc.21.md`](docs/release-notes/2026-12-23-0.1.22-rc.21.md). Not the latest stable release; `v0.1.20` is.

### Added

- **Required interactive widgets.** Drop-down, text box, check box, check-box list, radio, directory search, and scanner widgets can be marked Required. The default stays off, so existing layouts still accept a blank answer. Submit is refused on the kiosk and on the server when a required widget is empty, and nothing is written.
- **Data-table per-column Required.** Editable Data-table columns can be marked Required independently of the table schema. A blank save is refused on the kiosk and on the server. Yes/No columns still store Yes or No; Required only refuses a blank cell.

### Changed

- **Match-value row filter defaults (PR #41).** Table-backed drop-downs list **Match a specific value** first and default to it in the editor. Matching can target **None (empty / not set)**, **False (No)**, and **True (Yes)**. Directory lookup and Data-table display use the same `empty` operator, invert behavior, and Yes/No labels. Saved `all`, `hide_filled`, `only_filled`, and legacy `options_hide_filled: true` keep their previous meaning.

## [v0.1.22-rc.20] — 2026-12-23 (pre-release)

Notes: [`docs/release-notes/2026-12-23-0.1.22-rc.20.md`](docs/release-notes/2026-12-23-0.1.22-rc.20.md). Not the latest stable release; `v0.1.20` is.

### Added

- **Set-value row filters with invert.** Table-backed drop-downs, directory table lookup, and Data-table display can keep or hide rows that match a column value. Yes/No columns use a Yes/No picker. Invert keeps rows that do not match, including blank cells. Existing `hide_filled`, `only_filled`, and legacy `options_hide_filled` layouts stay unchanged.

## [v0.1.22-rc.19] — 2026-12-23 (pre-release)

Notes: [`docs/release-notes/2026-12-23-0.1.22-rc.19.md`](docs/release-notes/2026-12-23-0.1.22-rc.19.md). Not the latest stable release; `v0.1.20` is.

### Added

- **Drop-down only-filled row filter.** Table-backed drop-downs can show every row, hide filled or checked (Yes) rows, or show only filled or checked rows. Check-in lists can keep devices that are currently out. Existing layouts that only store `options_hide_filled` keep hiding filled rows.
- **Data-table date and time display formats.** Data-table display and interactive Data-table widgets can show `datetime` and `date` columns with admin-chosen presets or a custom pattern, in display local time, the server time zone, or UTC. Formatting is display-only: stored values, API payloads, CSV/exports, and reporting stay ISO-8601. Existing widgets with no format keep showing the stored timestamp.

### Changed

- **Drop-down hide-unavailable wording.** Table-backed drop-downs now explain that Yes/No columns hide rows set to Yes (true), while other columns hide rows that have a value. No (false) and blank stay on the kiosk list.

### Fixed

- **Data-table Appearance opacity.** Lowering opacity on Data-table and Data-table display widgets now fades the table background, header, alternating rows, gridlines, and borders while header, cell, and input text stay fully opaque.

## [v0.1.22-rc.18] — 2026-12-23 (pre-release)

Notes: [`docs/release-notes/2026-12-23-0.1.22-rc.18.md`](docs/release-notes/2026-12-23-0.1.22-rc.18.md). Not the latest stable release; `v0.1.20` is.

### Fixed

- **Kiosk reporting after a column change (PR #34).** Enabling or disabling reporting on a Data Tables column now records or stops `data_report_events` immediately for kiosk form inserts and updates, even when the layout was published before that change.

## [v0.1.22-rc.17] — 2026-12-22 (pre-release)

Notes: [`docs/release-notes/2026-12-22-0.1.22-rc.17.md`](docs/release-notes/2026-12-22-0.1.22-rc.17.md). Not the latest stable release; `v0.1.20` is.

### Fixed

- **Layout switch theme cleanup (PR #33).** Switching the player from a modern-themed layout to a classic layout now clears leftover modern-theme classes, attributes, and CSS variables, and drops per-layout listeners and timers.
- **Navigation layout authorization (PR #33).** Data-table display, field lookup, and related player data endpoints now allow layouts reached by button or countdown navigation from the display's assigned layout or layout set. Unrelated layouts still return 403.

## [v0.1.22-rc.16] — 2026-12-22 (pre-release)

Notes: [`docs/release-notes/2026-12-22-0.1.22-rc.16.md`](docs/release-notes/2026-12-22-0.1.22-rc.16.md). Not the latest stable release; `v0.1.20` is.

### Changed

- **Data-table widget styling (PR #32).** Data-table display and interactive Data-table widgets no longer use a Light / Dark / Match layout grid style. Admins set background, header, alternating-row, gridline, and text colors, plus opacity, font size, and font family. Existing widgets that still store `display_theme` keep a matching fallback until colors are customized.

## [v0.1.22-rc.15] — 2026-12-22 (pre-release)

Notes: [`docs/release-notes/2026-12-22-0.1.22-rc.15.md`](docs/release-notes/2026-12-22-0.1.22-rc.15.md). Not the latest stable release; `v0.1.20` is.

### Added

- **Field lookup (PR #31).** Check-in lookup is now a normal display widget named Field lookup. It reads a source widget (text box, drop-down, or scanner input), matches that value to a table column, and shows another column from the same row. Saved `checkin-lookup` widgets keep working.
- **Scanner input (PR #31).** Interactive layouts can add a Scanner input that focuses on open, commits on Enter or Tab, shows the scanned value, and stays unfocused until the user taps it again.

## [v0.1.22-rc.14] — 2026-12-22 (pre-release)

Notes: [`docs/release-notes/2026-12-22-0.1.22-rc.14.md`](docs/release-notes/2026-12-22-0.1.22-rc.14.md). Not the latest stable release; `v0.1.20` is.

### Changed

- **Excel-style Data-table widgets (PR #30).** Data-table display and interactive Data-table widgets render as a spreadsheet grid with cell borders, a sticky header, and alternating rows. Admins choose, reorder, and optionally lock displayed columns, and pick a Light, Dark, or Match layout grid style. The read-only widget stays display-only; the interactive widget is edited by tapping a cell on the kiosk.

## [v0.1.22-rc.13] — 2026-12-22 (pre-release)

Notes: [`docs/release-notes/2026-12-22-0.1.22-rc.13.md`](docs/release-notes/2026-12-22-0.1.22-rc.13.md). Not the latest stable release; `v0.1.20` is.

### Added

- **Per-column data reporting (PR #29).** Data Tables columns can opt in to reporting. Kiosk, display, and optional admin writes are recorded in the internal `data_report_events` log without changing user records. A new Reports tab shows frequent and returning values, activity trends, numeric summaries, retention settings, CSV export, and a clear action that leaves table records in place. Migration `0023_data_reporting`.

## [v0.1.22-rc.12] — 2026-12-22 (pre-release)

Notes: [`docs/release-notes/2026-12-22-0.1.22-rc.12.md`](docs/release-notes/2026-12-22-0.1.22-rc.12.md). Not the latest stable release; `v0.1.20` is.

### Changed

- **Data panel scoped to the selected widget (PR #28).** When a widget is selected, the Data tab shows only that widget's data properties, with a compact name/type header and a **Layout data settings** link. Layout-wide destinations, submission settings, warnings, and other widgets' mappings stay on the layout view shown when nothing is selected.

## [v0.1.22-rc.11] — 2026-12-22 (pre-release)

Notes: [`docs/release-notes/2026-12-22-0.1.22-rc.11.md`](docs/release-notes/2026-12-22-0.1.22-rc.11.md). Not the latest stable release; `v0.1.20` is.

### Fixed

- **Data-link pill clipped (PR #27).** The canvas data-link pill, label, and resize/rotation handles were clipped on modern and choice-styled interactive widgets. Clipping now happens on the widget content, so the pill and handles stay visible.

### Changed

- **Data-link pill on every interactive widget (PR #27).** The pill now also shows on button, check-in lookup, keyboard, and interactive data-table display widgets, with a popover of quick settings that matches each widget. Display widgets keep the plain label.

## [v0.1.22-rc.10] — 2026-12-22 (pre-release)

Notes: [`docs/release-notes/2026-12-22-0.1.22-rc.10.md`](docs/release-notes/2026-12-22-0.1.22-rc.10.md). Not the latest stable release; `v0.1.20` is.

### Added

- **Also set these columns on submit (PR #26).** Row-update rules gain a backward-compatible `set_values` map, so a layout can write fixed column values on submit (for example `Checked Out = Yes` on laptop sign-out and `Checked Out = No` on return) without a dummy form widget. The Data tab shows **Also set these columns on submit** with type-aware inputs, live summary text, and conflict warnings.

### Fixed

- **Bool `false` counts as available (PR #26).** A JSON `false` value is treated as not occupied and not filled, so a returned laptop can be checked out again and still appears in hide-filled dropdowns. `true` remains occupied/filled.

## [v0.1.22-rc.9] — 2026-12-22 (pre-release)

Notes: [`docs/release-notes/2026-12-22-0.1.22-rc.9.md`](docs/release-notes/2026-12-22-0.1.22-rc.9.md). Not the latest stable release; `v0.1.20` is.

### Added

- **Canvas data-link pill (PR #25).** A selected form widget shows a compact data-link pill on its canvas label, such as `Drop-down · Laptop Number`, `Unlinked`, or `Connect table`, with a **Match** badge when the widget is the update-mode match key. Clicking the pill opens a popover to pick a table, choose the column to save to, set Match row, and, for drop-downs, pull choices from the table or hide filled choices. The popover has **Save** for unsaved data settings and **More data settings…** to jump to the Data tab.

## [v0.1.22-rc.8] — 2026-12-21 (pre-release)

Notes: [`docs/release-notes/2026-12-21-0.1.22-rc.8.md`](docs/release-notes/2026-12-21-0.1.22-rc.8.md). Not the latest stable release; `v0.1.20` is.

### Changed

- **Editor Data tab (PR #23).** The Data tab reads submit mode, table, match column, and match widget as one sentence, with a live plain-English summary and mismatch warnings. Table-backed dropdowns are auto-wired field by field, Laptop sign-out / Laptop return / New submission presets are added, and less common settings move into a collapsed More options section.

### Fixed

- **Overlapping display power schedules (PR #24).** Overlapping display power schedules on the same display now resolve to one state each scheduler tick (`Power Off` > `Display Sleep` > `Power On`), so a sleep window no longer fights an overlapping power-on window. The schedule editor warns when enabled power windows overlap.

## [v0.1.22-rc.7] — 2026-12-21 (pre-release)

Notes: [`docs/release-notes/2026-12-21-0.1.22-rc.7.md`](docs/release-notes/2026-12-21-0.1.22-rc.7.md). Not the latest stable release; `v0.1.20` is.

### Fixed

- **Data Table column conversion (PR #22).** When every existing value converts to the new type, the old column is removed instead of being kept as a hidden duplicate, the original storage key is kept, and table-backed widgets such as dropdowns stay bound. A partial conversion still keeps unconvertible values in the hidden original field, and layouts and table settings are rebound to the new field.

## [v0.1.22-rc.6] — 2026-12-21 (pre-release)

Notes: [`docs/release-notes/2026-12-21-0.1.22-rc.6.md`](docs/release-notes/2026-12-21-0.1.22-rc.6.md). Not the latest stable release; `v0.1.20` is.

### Fixed

- **Table-backed dropdown options (PR #21).** `/api/data/options` reads the dropdown from the live saved layout, so a dropdown added after the last publish, or on a layout that was never published, lists its table values instead of an empty list. Editor Preview loads the same options through the editor-authenticated `GET /api/data/options/preview` instead of staying on `Loading…`.

## [v0.1.22-rc.5] — 2026-12-21 (pre-release)

Notes: [`docs/release-notes/2026-12-21-0.1.22-rc.5.md`](docs/release-notes/2026-12-21-0.1.22-rc.5.md). Not the latest stable release; `v0.1.20` is.

### Changed

- **Data section properties (PR #19).** Remaining database property fields, including the check-in lookup and data-table display controls, are edited in the Data section instead of Widget Content.

### Fixed

- Active `power_on` display schedules no longer re-queue `display_power` every 30 seconds while the output is already in the scheduled state. The player also treats a redundant `display_power` command as a no-op so sway, Chromium, and the renderer are not restarted.

## [v0.1.22-rc.4] — 2026-12-20 (pre-release)

Notes: [`docs/release-notes/2026-12-20-0.1.22-rc.4.md`](docs/release-notes/2026-12-20-0.1.22-rc.4.md). Not the latest stable release; `v0.1.20` is.

### Changed

- Same server and client code as `v0.1.22-rc.3` (the main server ts2 Dec 16-18 changes). Three JavaScript integration tests are updated for the Data tab consolidation and unified data tables, so the signed release bundles build. `v0.1.22-rc.3` was published without files.

## [v0.1.22-rc.3] — 2026-12-20 (pre-release)

Notes: [`docs/release-notes/2026-12-20-0.1.22-rc.3.md`](docs/release-notes/2026-12-20-0.1.22-rc.3.md). Not the latest stable release; `v0.1.20` is.

### Added

- **Data-table display widget.** Read-only view of selected data table columns with an optional filter; can be editable on interactive layouts.
- **Data table deletion with a 30-day grace period** and restore from Archived. Migration `0022_data_table_deletion_grace`.
- **Interactive button opacity.**
- **Display schedules** with day-specific windows and several intervals per day. Migration `0006_schedule_day_windows`.

### Changed

- Widget data settings are gathered on the editor's Data tab, which shows for all layouts.
- The per-property reset buttons are removed from the Properties panel.
- Matching-row updates record the player attribution.
- **Unified data tables.** Tables created from forms and imported directories now use one runtime model. Every table supports CSV import/upsert/replace, unique-key configuration, hand row add/edit/delete, lookup/dropdown sources, and kiosk insert or matching-row update. Existing persisted kind values remain readable for compatibility; the editor no longer exposes separate table types.
- Versioning is unchanged from `v0.1.22-rc.2`: only `release-tag.txt` carries the suffix (`v0.1.22-rc.3`); the crate and the four first-party add-on packages are `0.1.22` (`max_server_version` 0.1.23).

## [v0.1.22-rc.2] — 2026-12-15 (pre-release)

Notes: [`docs/release-notes/2026-12-15-0.1.22-rc.2.md`](docs/release-notes/2026-12-15-0.1.22-rc.2.md). Not the latest stable release; `v0.1.20` is.

### Added

- **Properties panel redesign.** Widget, Layout, and Data tabs, one section order for every widget, setting search, per-property reset, multi-select edits, add-on widget settings, and a layout background color or image.
- **Controls for settings that had none.** Text alignment, shadow, and outline; Hide typed text with a kiosk eye toggle; number-pad minus and decimal keys; video sound priority; embed and Google Slides settings; and more.
- **Drop-down options from a data table column**, with an optional filter that hides rows whose chosen field is already filled.
- **Update the matching row** on submit: match a directory row, refuse or overwrite a filled field, clear fields (check-in), write the time, and optionally log a submissions row.

### Changed

- An embed's aspect ratio is now applied, including the previously unused `aspectRatio` value in older layouts.
- Versioning is unchanged from `v0.1.22-rc.1`: only `release-tag.txt` carries the suffix (`v0.1.22-rc.2`); the crate and the four first-party add-on packages are `0.1.22` (`max_server_version` 0.1.23).

## [v0.1.22-rc.1] — 2026-12-15 (pre-release)

Notes: [`docs/release-notes/2026-12-15-0.1.22-rc.1.md`](docs/release-notes/2026-12-15-0.1.22-rc.1.md). Not the latest stable release; `v0.1.20` is.

### Added

- **Directory tables.** A data table can be kiosk submissions or a directory you import and edit. CSV import (append/update or replace) with preview, hand add/edit/delete, history, a ghost row for new directory rows, and header sorting that does not rewrite stored order.
- **Google Workspace directory.** Settings page, read-only sync, domain-wide delegation. Migration `0017_google_directory`.
- **Directory search box.** Suggestions from Google staff, today's sign-ins, or a local directory table. The display name saves into a data-table column like a text box, including text typed without picking a suggestion. Email can be mapped to its own column.
- **Modern widget theme** and Modernize look. Migration `0019_interactive_theme`.
- **Button Look:** custom color or image.
- **On-screen keyboard:** toolbar settings, Always open, key colors, one-shot Shift, caps lock on a double-tap, insert at the caret, and scan-field taps ignored.
- **Scan check-in** and choice controls. Migration `0018_open_entries`.
- **Display wake.** The player waits until the server lists the display, and the client waits for the DRM output and sends one heartbeat before restarting the renderer.
- Migrations `0020_directory_tables` and `0021_record_sort`.

### Changed

- Versioning follows the repository's RC convention: only `release-tag.txt` carries the suffix (`v0.1.22-rc.1`); the crate and the four first-party add-on packages are `0.1.22` (`max_server_version` 0.1.23).

## [v0.1.21-rc.1] — 2026-12-08 (pre-release)

Notes: [`docs/release-notes/2026-12-08-0.1.21-rc.1.md`](docs/release-notes/2026-12-08-0.1.21-rc.1.md). Not the latest stable release; `v0.1.20` is.

### Changed

- **The E-sign bridge is managed from System → Add-ons.** Its standalone page and sidebar entry are removed; the **Signed add-on packages** card has a **Manage** button that opens the same panel (pairing, health, custom CA, queue, entries, forms, tools) in a window. The API is unchanged.
- **Generic Manage hook:** the host declares a panel per add-on (`manage` in `GET /api/addons/_v2`); panels register with `window.AddonManage`.
- Versioning follows the repository's RC convention: only `release-tag.txt` carries the suffix (`v0.1.21-rc.1`); the crate and the four first-party add-on packages are `0.1.21` (`max_server_version` 0.1.22).

### Tests

- The updater offers a pre-release only on the `rc` channel (default `stable` never sees one); add-on and server version checks cover `0.1.20 < 0.1.21-rc.1 < 0.1.21`.

## [v0.1.20] — 2026-12-08

Notes: [`docs/release-notes/2026-12-07-0.1.20.md`](docs/release-notes/2026-12-07-0.1.20.md). Supersedes v0.1.19 (see below).

### Added

- **E-sign bridge add-on (`screentra.esign-bridge`).** Pairs signage with a separate Screentra E-sign server (URL and one-time pairing code; the CA and the server's Ed25519 key are confirmed by fingerprint and pinned; the bridge's own key is a 0600 file under `addon-secrets/`). Every call is signed with a fresh nonce and answers must be signed over it; forged, replayed or unsigned answers count as unavailable. Interactive layouts bound to an e-sign form forward each kiosk entry to that server. While it is unreachable, anonymous and external-identity entries wait in `layout_deliveries` (PIN stripped) and are sent on recovery; PIN and kiosk-identity entries get HTTP 424 `signing_unavailable` and the player shows a banner. Admin page: connection and health, entries, forms (starter layouts), tools. Ships disabled. Docs: `docs/esign/bridge.md`.

### Removed

- **The built-in E-Signatures add-on (`screentra.esign`).** Its admin page, kiosk (`/esign-kiosk`), signer portal, `/esign-test` and the player's e-sign test mode, the `/api/esign` routes, the form builder, the bundled forms, PDF rendering and sealing, the seal key handling, signer e-mail, its tests and its docs. The E-sign bridge is now the only provider of the **E-signature form** destination, so the bridge/built-in mutual exclusion (`esign_conflict`) is gone too.
  - A stored `screentra.esign` add-on record (enabled or not) is removed at startup; listing add-ons never fails on it.
  - Layout revisions published for the built-in add-on are refused with HTTP 409 before anything is stored (also when the layout sends to a table as well), so players do not spool and resend them. A delivery still waiting for the built-in add-on fails once instead of retrying. The editor's test button gives the same answer.
  - **Database:** the legacy `esign_*` tables and migrations 0010–0013, 0015 and 0016 are kept unchanged in the migration ledger. Nothing reads or writes them any more, and nothing is dropped: an upgraded server keeps whatever signed documents it had (in the database and in backups), and fresh installs run the same migration history, so the two never diverge. Files under `<data>/esign/` (sealed PDFs, seal key) are left in place.
  - The Google service-account key stays at `<data>/esign/google-service-account.json` (or `SCREENTRA_GOOGLE_SA_PATH`), so existing Google connections keep working; its directory is created mode 0700.

### Fixed

- **E-sign bridge: no double send.** The bridge monitor's recovery drain reset the retry time of every waiting entry, which also released the lease on an entry the delivery worker was sending at that moment (both run on 30-second timers), so the E-sign server received it twice. Queue passes now take one process-wide lock. Regression test with a slow E-sign server.

### Changed

- First-party add-ons (weather, traffic, camera, E-sign bridge) are version `0.1.20` with `max_server_version` `0.1.21` (exclusive).

### CI and tests

- New test: every bundled first-party package manifest must pass the same validation as `screentra-addon pack` (the v0.1.19 release build failed there after CI had passed).

## [v0.1.19] — 2026-12-08 (no files; superseded by v0.1.20)

The GitHub release `v0.1.19` was published, but its release build failed while packing the first-party add-ons: the E-sign bridge manifest description was longer than the 500-character limit. It has no assets; the tag was not moved. v0.1.20 is the same release with a shorter description, the new manifest test and the version bump.

## [v0.1.18] — 2026-12-07

Notes (draft): [`docs/release-notes/2026-12-07-0.1.18.md`](docs/release-notes/2026-12-07-0.1.18.md).

### Security

- **TLS to PostgreSQL.** `sslmode` (`disable`, `prefer`, `require`, `verify-ca`, `verify-full`), `sslrootcert` (PEM or `system`) and optional `sslcert`/`sslkey`, in the connection string or as `SIGNAGE_DATABASE_SSL*` in `server.env`. The default is unchanged (`disable`; the installer's Unix socket never uses TLS). `require` and stronger never fall back to plain text, and a setting that cannot be loaded stops startup. Backups pass the same settings to `pg_dump`/`psql`. In-tree connector on the existing rustls stack, no new dependencies. Runbook: `docs/runbooks/postgres-tls.md`.
- **The player installer is stamped and signed at build time.** The served installer, its signature and the player bundle are no longer committed (they had gone stale: 0.1.17 still served the 0.1.13 stamp from a checkout). `tools/stamp-player-installer.py` generates them; the release and nightly workflows sign with the client-update key and refuse a key that does not match the pinned public key, and the server update bundle now ships a freshly built `player-client-bundle.tar.gz`.

### Fixed

- **Player capability expiry.** The browser player's 1-hour capability is renewed 5 minutes before it ends while the screen is idle. Someone using the screen is not interrupted by the expiry redirect (bounded 5-minute grace), and a form submitted with an expired capability goes to the local renderer spool, which sends it with a fresh capability, instead of failing and being lost.
- The heartbeat logs a clear message when the server rejects the client credential (for example after a reinstall on the same machine: delete the old entry on the Clients page).
- **Player installer:** the player's home comes from the passwd database (`SCREENTRA_BOARD_USER`, default `board`), runtime paths are guarded against symlinks out of the install tree, and `SCREENTRA_INSTALL_MODE=offline` installs without starting services or checking in (for images). The nine quarantined ISO contract tests pass and are no longer skipped.

### Changed

- `postgres.rs` reads every column with checked `try_get` (275 reads; the rest of 0.1.17's panicking `row.get` calls). No behaviour change for valid rows; a type mismatch is now an error instead of a panic.
- First-party add-ons (weather, traffic, camera) are version `0.1.18` with `max_server_version` `0.1.19` (exclusive).

### CI and tests

- CI stamps the installer, signs it with a throwaway key, and runs a release packaging dry run (player bundle and server update bundle with throwaway keys; nothing is published). Tests guard that the generated files stay out of git.
- PostgreSQL TLS tests against a throwaway TLS cluster (`TEST_PG_TLS=1 tools/test-postgres.sh`): verify-full, verify-ca, require, prefer, disable, wrong CA, client certificate, the pool and `psql` with the backup environment.
- Behavioural test for the player capability renewal.

### Not in this release

- `static/install/screentra-cast-installers.tar.gz` (legacy 10 MB installer archive, served at `/install/screentra-cast-installers.tar.gz`) still contains an old installer copy; replacing or dropping it is left for a later release.
- No re-enrollment or compatibility work for players installed before this release; they are to be reinstalled with the current installer.

## [v0.1.17] — 2026-12-07

Cleanup release. Notes (draft): [`docs/release-notes/2026-12-07-0.1.17.md`](docs/release-notes/2026-12-07-0.1.17.md).

### Fixed

- **First-party add-ons replace stale installed copies.** Weather, traffic and camera are version `0.1.17` with `max_server_version` `0.1.18`. Seeding skips an installed copy whose version is the same or newer, so a server that already had them installed with an old compatibility window (for example `max_server_version` below 0.1.14) kept the copy it couldn't load. The version bump makes the seed replace them. A test covers the upgrade path, and another checks that bundled first-party versions are never older than the server.
- **ISO installer:** the completion gate and `grub-install --bootloader-id` used the EFI directory `Screentra Cast` unquoted, so bash split it at the space. The gate always failed on a real install, and grub got a stray `Cast` argument.
- **Nightly bundle manifest** now records `git_commit` and `build_time` (the workflow passes `SIGNAGE_GIT_COMMIT`/`SIGNAGE_BUILD_TIME` to `--build-update-bundle` and checks them).
- No compiler warnings left in the server's bin and test builds.
- **Backups of servers with hard-linked files can be restored again.** `tar` wrote hard-link entries (for example from rollback snapshots made with `cp -al`), and restore rejected the whole archive. Backups now store those files as regular files (`--hard-dereference`).
- **Restore keeps directory permissions.** Restored private directories (add-on storage, e-sign PDFs) came back `0755`, after which the server refused add-on storage as insecure. Extraction now applies the archived directory modes.
- **Restore keeps local backups.** Restores used to leave the local backup files in the `data.pre-restore-*` copy; the backups directory now moves to the restored data directory.

### Security

- **Escalating e-sign PIN lockout.** Five wrong PINs still lock for 5 minutes. Each further lockout within 24 hours doubles that (10, 20, 40 minutes, ... capped at 24 hours) until an admin unlocks or resets the PIN. The count comes from the audit log, so there is no migration.
- **Optional backup encryption.** With `SCREENTRA_BACKUP_ENCRYPTION_KEY_FILE` set, server backups are written as `*.tar.gz.enc` (chunked AES-256-GCM). Restore and upload decrypt transparently with the same key. Runbook: `docs/runbooks/backup-encryption.md`.

### Changed

- **Sealed e-sign PDFs are stored as files** (`<data>/esign/pdfs/<sha256>.pdf`, mode 0600) instead of base64 in `esign_revisions`. Migration 0016 adds `pdf_path` and makes `pdf_b64` nullable. Existing revisions keep their database copy and stay readable and verifiable, and nothing is rewritten. Backups already include the data directory.
- PDF rendering, hashing and sealing run off the async workers (`block_in_place`), so a large form no longer stalls other requests on that worker.
- **Static files:** text assets are gzipped when the client asks for it, and every static response carries `Cache-Control: no-cache`, so browsers revalidate (304) instead of running stale UI code after an update. `/install/` (installers and signatures) is always served byte for byte.
- `postgres.rs`: 45 panicking `row.get` reads that already sat in an error-returning context now use `try_get`.
- Removed the duplicate 10 MB `static/install/ripley-signage-server-bundle.tar.gz` (identical to `screentra-cast-installers.tar.gz`) and a stale, unreferenced kiosk unit. `docs/maintenance/duplicate-files.md` lists what stays on purpose.

### CI and tests

- `iso/tests` now gate CI. Nine contract tests for player-installer features that are not implemented yet (passwd-based home lookup, runtime path guard, offline mode) are skipped with their reasons (`iso/README.md`).
- New tests: add-on seed upgrade path, lockout schedule and reset, PDF file storage and the legacy fallback, the backup encryption format (tamper, truncation, reorder, wrong key) and an HTTP encrypted backup round trip, and static compression and byte-exact installer serving.

### Not in this release

- PostgreSQL TLS: plan in `docs/plans/postgres-tls.md`.
- The committed `static/install/player-client.sh` keeps its last signed stamp; re-stamping needs the client-update signing key (`docs/runbooks/ci-and-signing-keys.md`). The release workflow stamps and signs what ships.

## [v0.1.16] — 2026-12-07

Patch release. Supersedes `v0.1.14` and `v0.1.15`, whose GitHub release builds failed and have no files. Same product as 0.1.14, plus the 0.1.15 compatibility and test fixes, and a `serde_json` 1.0.157 bump (RUSTSEC-2026-0649, RUSTSEC-2026-0650) in the add-on host and the weather and traffic providers. Notes: [`docs/release-notes/2026-12-07-0.1.16.md`](docs/release-notes/2026-12-07-0.1.16.md).

### Fixed

- Add-on host `serde_json` 1.0.154 → 1.0.157. The v0.1.15 release CI failed `cargo audit` on `addon-host/Cargo.lock` (RUSTSEC-2026-0649, RUSTSEC-2026-0650). The server lockfile already had 1.0.157.
- Weather and traffic provider lockfiles had the same 1.0.154 advisories. Traffic's pin is now `=1.0.157` (same as the core). Both provider WASM binaries were rebuilt and `wasm.sha256` updated.
- First-party weather, traffic and camera `max_server_version` is `0.1.17` (exclusive), so they accept core 0.1.16.
- CI `cargo audit` now covers the weather and traffic provider lockfiles as well as the server and add-on host.

## [v0.1.15] — 2026-12-07

Superseded by `v0.1.16`. The GitHub release build failed and has no files. Patch release. Supersedes `v0.1.14`, whose GitHub release build failed and has no files. Same product as 0.1.14, with a first-party add-on compatibility fix so the signed seed verifies against core 0.1.15, and a more reliable add-on CPU-limit test. Notes: [`docs/release-notes/2026-12-07-0.1.15.md`](docs/release-notes/2026-12-07-0.1.15.md).

### Fixed

- First-party weather, traffic and camera packages set `max_server_version` to `0.1.16` (exclusive), so they accept core 0.1.15. The 0.1.14 seed used `0.1.14`, which the verifier treats as "older than 0.1.14", so the release pack step failed and `v0.1.14` has no assets.
- CI and `tools/pack-first-party-addons.sh` check that first-party `max_server_version` is strictly newer than the server crate version.
- The add-on host OS CPU-limit test uses the helper's hard fuel ceiling (`HARD_FUEL`), so fuel cannot run out before the 1-second rlimit on fast runners.

## [v0.1.14] — 2026-12-07

Superseded by `v0.1.16`. The GitHub release build failed and has no files. Stable release. Ships the code tested as `v0.1.14-rc.1` (plus CI fixes). Merges the e-sign forms add-on with its destinations work, the SQLite removal and the audit hardening on top of 0.1.13. Notes: [`docs/release-notes/2026-12-07-0.1.14.md`](docs/release-notes/2026-12-07-0.1.14.md).

### Added

- **E-signature forms add-on** (`screentra.esign` 0.2.0, ships disabled; turn it on under System › Add-ons): form builder, kiosk and staff-portal signing, multi-step signatures, emailed signing links, Google sign-in, sealed PDFs with an audit page, and a **Test form** preview. See `docs/esign/README.md`. Migrations 0010–0013.
- **Send data to…** destinations for interactive layouts: a layout's submissions can fan out to the data table, e-sign and Google Sheets, with per-widget mappings, delivery status, retries and a test mode. See `docs/destinations.md`. Migration 0014.

### Security

- Rate limits key on the socket peer address; `X-Forwarded-For` is only read from `SIGNAGE_TRUSTED_PROXIES`. Admin login lockout is per account and address (5 per 5 minutes) with a separate per-address cap, so one person can no longer lock every admin out. `/api/log` is rate limited (120 per minute per address).
- Player capabilities, step-up and other signed tokens use a random key in the data directory (`signing.key`, 0600) instead of the SHA-256 of the admin password. Tokens signed with the old key keep working for `SIGNAGE_LEGACY_TOKEN_GRACE_HOURS` (default 7 days). `--rotate-signing-key` rotates it.
- `/metrics` answers loopback, `SIGNAGE_METRICS_ALLOW` and admin sessions only.
- The dashboard sends its bearer token only to same-origin requests.
- Signed update bundles older than the installed release are refused unless `SIGNAGE_ALLOW_UPDATE_DOWNGRADE=1`.
- The ICS proxy pins the resolved address, so a name that resolves to a private address is refused at connect time.
- `X-Content-Type-Options: nosniff` on every response.
- Dependencies updated; `cargo audit` reports no vulnerabilities (zip 9, rustls, rustls-webpki, webpki-roots, url, ctutils). `lru` removed.

### Fixed

- PostgreSQL uses a connection pool and reconnects after the database restarts; transactions no longer open a new connection each.
- Client registration stores `display_key`, `gpu`, `gpu_driver` and `drm_device`, and commits through the transaction handle (no more "there is no transaction in progress" warnings).
- A layout with a widget type this server does not know loads, with the widget shown as text, instead of failing.
- The scheduler checks `display_settings` rows before running them and awaits its power-command audit events.
- Backup shares mount through a root-owned socket-activated helper; `sudo` never worked under `NoNewPrivileges`.
- The e-sign destinations worker logs database errors and backs off instead of treating them as an empty queue.
- Graceful shutdown on `SIGTERM` and in-app restarts.
- Client registration reads one row instead of every client; signer email lookups use a `LOWER(email)` index (migration 0015); Argon2 checks run off the async workers.
- Backups on installer-configured servers: `pg_dump`/`psql` were given the connection from `SIGNAGE_DATABASE_URL`, which only worked for `postgres://` URLs; the installer writes the libpq `key=value` form, so creating or restoring a backup failed. Both forms work now.
- The restore dry run no longer warns that `data/signage.db` is missing; `contains_core_database` now reports whether the archive has `data/postgresql.sql`.
- The version page shows the PostgreSQL database (name and host, never credentials) instead of a `signage.db` path.
- PostgreSQL now enforces the same 10,000-item bounds as the old SQLite code for scene assignments and layout-set entry replacement, and the schedule-run history has a stable newest-first order.

### CI

- New `ci.yml`: Rust tests on a throwaway PostgreSQL, add-on host tests, clippy, `cargo audit`, pytest and the JS integration tests. Nightly and release builds use `--locked` and run only after CI passes. Nightly bundles are signed with `SCREENTRA_CAST_NIGHTLY_UPDATE_SIGNING_KEY`; see `docs/runbooks/ci-and-signing-keys.md`.
- The add-on host tests run with unprivileged user namespaces enabled on the runner and retry once; failures show up in the run annotations.
- The JS suite is green: stale tests fixed, `update-audit-lifecycle` (removed update-bundle APIs) deleted.

### Removed

- Dead code: the unused trusted-service gateway/credentials/database modules and about 940 further lines the compiler flagged as unused; `static/music.html`, the add-on widget preview test page, a duplicate share-helper copy and two one-off scripts.
- Settings: remove the leftover **update test** collapsible on the System page. The Version Manager (check, update, revert) is unchanged.
- **SQLite backend.** PostgreSQL is the only supported database. The `rusqlite` dependency (and the bundled `libsqlite3-sys` it pulled in) is gone, along with the SQLite schema and its legacy migrations, the SQLite-only scheduler loop, the unused UDP discovery listener, the unused SQLite state-bundle export/import, and `POST /api/system/maintenance/vacuum` (SQLite VACUUM; it already answered 501 on PostgreSQL servers). `SIGNAGE_REPOSITORY_BACKEND` may be unset or `postgres`; `sqlite` now stops the server at start-up with a pointer to `tools/migrate_sqlite_to_postgres.py`, which stays as an offline import tool for old installs. The legacy `install-server.sh` developer installer no longer installs `sqlite3` and requires `SIGNAGE_DATABASE_URL`.

### Tests

- Every Rust test that used an in-memory or temporary SQLite database now runs on PostgreSQL. `tools/test-postgres.sh` runs the suite against a throwaway cluster; CI can set `TEST_DATABASE_URL` instead. The SQLite repository tests were ported to `src/postgres_repository_tests.rs`, and the scheduler tests now drive the production repository scheduler.

## [v0.1.13] — 2026-12-06

First stable release since [v0.1.8](https://github.com/Sandvich21/screentra-cast/releases/tag/v0.1.8). Ships the code tested as `v0.1.13-rc.4`.

Full notes: [`docs/release-notes/2026-12-06-0.1.13.md`](docs/release-notes/2026-12-06-0.1.13.md).

This release includes the 0.1.12 add-on work (weather, traffic and camera as first-party add-ons; legacy routes return 410) and the 0.1.13 candidates: offline-first players and font sync (rc.1); the layout editor, data tables, offline forms and kiosk/touch/logrotate fixes (rc.2); in-app server updates that restart themselves and full-SemVer update checks (rc.3); and the Revert/rollback fix plus process uptime (rc.4).

**Upgrade caveats:** servers on `v0.1.13-rc.1` or `rc.2` need one manual `sudo systemctl restart screentra-cast-server` after the first in-app update. Clients installed before commit `85718e4` need a one-time manual installer re-run ([runbook](docs/runbooks/client-before-85718e4-manual-update.md)).

## Earlier releases

- [v0.1.14-rc.1](docs/release-notes/2026-12-07-0.1.14-rc.1.md) — Release candidate for 0.1.14.
- [v0.1.13-rc.4](docs/release-notes/2026-12-06-0.1.13-rc.4.md) — Revert finds the retained previous version; process uptime.
- [v0.1.13-rc.3](docs/release-notes/2026-12-06-0.1.13-rc.3.md) — In-app update restarts by itself; full-SemVer checks.
- [v0.1.13-rc.2](docs/release-notes/2026-12-06-0.1.13-rc.2.md) — Layout editor, data tables, offline forms, kiosk fixes.
- [v0.1.13-rc.1](docs/release-notes/2026-12-05-0.1.13.md) — Offline-first players, font sync, install scripts.
- [v0.1.12-rc.1](docs/release-notes/2026-12-03-0.1.12-legacy-removal.md) — First-party add-ons; legacy weather/traffic/camera routes removed.
- [v0.1.8](https://github.com/Sandvich21/screentra-cast/releases/tag/v0.1.8) — previous stable.
