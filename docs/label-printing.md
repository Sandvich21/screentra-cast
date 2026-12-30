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

## Related

- Dashboard **Print label** on a Data Tables row still uses `POST /api/print-jobs`.
- Printers and label templates stay on the Printers and Templates pages.
