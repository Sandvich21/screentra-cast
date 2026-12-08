# Send data to: where an interactive layout's data goes

Layouts marked **Interactive** have a second drop-down, **Send data to**, directly under the **Properties** drop-down in the layout editor. (The old *Integrations* entry in the Properties drop-down was only a "coming soon" placeholder; it had no settings and has been removed.)

| Destination | Needs | What an entry does |
|---|---|---|
| **Data collection** (default) | nothing | Saves one record in a built-in Data Table. |
| **E-signature form** | the E-sign bridge add-on, paired with a Screentra E-sign server | Sends the entry to a form on that server, which creates the draft (or signed document). See `docs/esign/bridge.md`. |
| **Google apps** | a Google service account | Appends one row to a Google Sheet. |

Tick **Send to more than one destination** and the drop-down becomes a multi-select; every chosen destination gets its own settings section. Settings are saved with **Save data settings** and take effect when the layout is published (the published revision pins the destinations, the table version and the form version).

## How a submission is delivered

* One destination: unchanged. The player posts to `/api/data/submit` and the server writes to that table or form.
* Several destinations (or Google): the player also sends each widget's value by widget id (`widget_values`). The server
  1. refuses anything the person can fix (a missing required field, a wrong PIN) **before** writing to any destination, and answers with errors keyed by widget (`w:<widget id>`);
  2. checks identity first (the e-sign form), then writes the table, then queues the Google row;
  3. keeps one row per destination in `layout_deliveries` (`delivered`, `pending` = waiting to retry, `failed`);
  4. never repeats a destination on a replay: the client's UUID is the key in every destination (`data_records.id`, the bridge entry id on the E-sign server, `layout_deliveries (record_id, destination)`).
* If the first destination refuses, the kiosk hears about it and nothing was written. If a *later* destination fails (Google is down, a table was archived), the entry is still accepted, that destination is retried on its own (1 min, 5 min, 15 min, 1 h, 3 h, 6 h, then every 12 h, 14 tries; a missing Google connection or missing share is retried every 10 minutes for 7 days), and the others are not touched. **Delivery status** in the editor and `GET /api/layouts/{id}/deliveries` show what is waiting, with **Retry now** (`POST /api/deliveries/{id}/retry`). Data Table records (`GET /api/data/tables/{id}/records`) carry a `deliveries` list per entry.
* What was typed is kept in a delivery row only until it is delivered (then the row keeps just the result). A PIN is never kept.
* Offline kiosks: the cached renderer spools the whole record, including `widget_values`, and replays it with the same UUID.

## Test mode

The editor preview and **Test with layout** call `POST /api/layouts/{id}/test-submit`. It runs the same checks as a real submission and says what each destination *would* do (data table: "would save one record"; e-sign: the E-sign server's dry-run answer; Google: the row it would add). It never writes a record, a draft, a document or a delivery, never sends to Google and never emails. The e-sign check needs the bridge on and paired.

## Google apps

The server signs in with a **service account** (no Google sign-in for the kiosk and no OAuth consent screen):

1. In Google Cloud, enable the **Google Sheets API** and create a service account with a **JSON key**.
2. In the layout editor choose *Send data to › Google apps › Connect Google…* (administrators only) and paste the key. It is stored in `$SIGNAGE_DATA_DIR/esign/google-service-account.json` (mode 0600, in a mode 0700 directory; the path predates the removal of the built-in e-sign add-on and is kept so existing connections keep working) and is never shown again. `SCREENTRA_GOOGLE_SA_PATH` overrides the location.
3. Share the spreadsheet with the service account's address (shown in the panel) as **Editor**.
4. Paste the sheet link, name the tab, choose which widgets become columns, then **Check** and **Save data settings**.

Row 1 of the tab is not written for you; the panel shows what it should read. Rows are appended with `valueInputOption=RAW`. Until Google is connected, entries are queued (and survive restarts); they are sent as soon as it is.

Google is at-least-once: if the server stops in the instant between Google accepting a row and the delivery row being updated, that one row can be sent twice. Everything else is exactly-once.

## Migration

Nothing needs to be done. A layout bound to an e-sign form becomes **E-signature form** (0.1.19: a form on a paired E-sign server; revisions published for the removed built-in add-on are refused with HTTP 409 until the layout is bound through the bridge and published again) (plus **Data collection** if it had already written data records, so its history stays reachable); a layout bound to a table, or to nothing, is **Data collection**. Existing per-widget mappings (`data_field_id`) are read for the destination they fit (`f.*`, `r.*`, `$pin` are form fields; anything else is a table field); widgets mapped to several destinations also carry `props.dest_fields`. A layout with a single table or form publishes exactly the same capture as before.
