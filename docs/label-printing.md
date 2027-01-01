# Label printing from interactive layouts

Interactive layouts can print a Brother QL label without calling the print API from a script.

## Print when the form is submitted

On the layout editor **Data** tab, after the data-collection settings, **When submitted, print a label** stores rows in `print_triggers`.

Each rule has:

- an enable toggle
- a label template from `/api/label-templates`
- a target: this kiosk's printer, or a specific printer from `/api/printers`
- copies from 1 to 5

The editor warns when the template's data source table is not the layout's capture table. **Save data settings** writes `PUT /api/layouts/{id}/print-triggers`.

A successful kiosk submit enqueues **every enabled** `submit` trigger, in stored order. The thank-you overlay still follows the first job through `/api/print-jobs/{id}/kiosk-status`. Extra jobs print on their own printers.

## Print label button

A button widget can use the **Print label** action. The inspector takes the same template, target, and copies fields. At runtime the player prints the record currently in context:

- the record just submitted
- a field-lookup or directory pick
- a selected data-table row
- no record, when the template is static

The kiosk posts `POST /api/data/print-label` with the player capability (same auth model as other kiosk data reads). The server reads template, target, and copies from the **published** button, clamps copies to 1–5, and resolves **this kiosk's printer** to the submitting client's printer. Double taps are debounced. The existing kiosk print overlay shows status.

Older players ignore the new button action and extra lookup/table fields. The button runtime lives in `static/js/player.js`, which the server serves and the cached renderer refreshes from the server. A player-client package update is not required for this change.

## Office printers

Brother QL printers stay on the USB raster path. Office printers use driverless IPP Everywhere through the player that can reach them. The Cast server does not probe printer addresses, and `cupsd` on the player listens on localhost only.

### Add an office printer by IP

1. Update the player that can reach the printer. The player heartbeat reports `cups_ready` when localhost CUPS is accepting connections.
2. On **Printers**, choose that player and enter the printer IP or hostname in **Add by IP**.
3. The player probes `ipp://` and `ipps://` on that host and reports make, model, color, duplex, and media.
4. Add the discovered printer. It stays tied to that player. A network printer is not shared across players.

Optional mDNS discovery stays off unless `SCREENTRA_PRINTER_MDNS` is set. Add by IP is the path for printers that do not advertise across VLANs.

QL scan, add, roll override, auto-cut, and USB raster printing are unchanged.

### Sheet labels and the cursor

Templates → Label groups sizes into **DK rolls**, **Pages**, and **Sheets**. Letter is first among pages. Avery 5160 is first among sheets, then the A4 equivalent.

A sheet template designs one label cell. Each print request prints one label and advances that printer's sheet cursor. On the sheet preview, pick the start cell or **Reset cursor**. Printer settings can also set or reset the cursor.

DK sizes print only on QL printers. Page and sheet sizes print only on standard printers.

### Paper mismatch and scale-to-fit

QL wrong-roll hold does not apply to Letter or A4. For a standard printer, the job is held when `media-ready` (or the printer paper setting) is not the template page size, unless **Scale to fit on mismatch** is on. A held job does not advance the sheet cursor.

Color is used only when the printer reports color support and **Print in color** is on. Label jobs stay one-sided.

### Retention

Standard jobs store a PDF. QL jobs store a PNG. Both use the same retention settings on the Printers page:

- Job files are deleted when the job finishes if **Keep job images after finish** is 0.
- Otherwise files are kept for that many hours, then removed.
- Job history rows are removed after **Keep job history** days.
- Field values are never stored in job history.

### Troubleshooting `cups_ready`

- `cups_ready` false: the player cannot open `127.0.0.1:631`. Confirm the updated player installed CUPS, `cups.service` is running, and `cupsd` still listens on localhost only.
- Add by IP finds nothing: the chosen player must be able to reach the printer. The server will not probe the IP itself.
- Office jobs stay queued: older players that only understand PNG jobs are not offered PDF jobs. Update that player. The PDF-job gate stays until it is removed in 0.1.23.
- QL printing still works on older players. A server update alone does not change the QL raster path.

## Related

- Dashboard **Print label** on a Data Tables row still uses `POST /api/print-jobs`.
- Printers and label templates stay on the Printers and Templates pages.
