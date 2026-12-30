# Shared template elements

Layout widgets, widget templates, layout-page templates, Brother QL labels, and hall-pass badges share one element catalog.

## Registry

The browser catalog is `static/js/element-registry.js`. Each element declares capabilities:

| Capability | Meaning |
| --- | --- |
| `printable` / `labelSafe` | Static 1-bit output (text, line, rectangle, image, QR, barcode, date/time) |
| `dataBind` | Content can be static text or a data-table field / built-in, with prefix, suffix, and format |
| `layout` / `page` / `widgetTemplate` / `hallPass` | Which editors may offer the element |
| `live` | Video, camera, weather, and other non-printable feeds |
| `interactive` | Kiosk form controls |

Palettes call `ElementRegistry.forMode(mode)`. Label mode hides live and interactive widgets. When a label is open, the Templates sidebar hides the widget-template palette so the only addable items are the label elements. Widget-template mode keeps the native visual builder and adds generic QR and barcode elements. Layout mode keeps the existing display widgets and adds line, QR, and barcode. The legacy Labels page is retired; `#labels` and `?page=labels` open Templates → Label. Auto-generate is no longer a UI path; `POST /api/label-templates/auto-generate` remains for API clients.

The server widget-type list stays in `src/widget_registry.rs`. Wire strings are never renamed.

## Data binding

Display and print binding is a property of the element (`props.source`, `field_id`, `field_key`, `builtin_key`, `prefix`, `suffix`, `format`). Kiosk **Saves to field** (`data_field_id` and the Data tab) is unchanged.

The old label field menu is gone. The label toolbar **Data source** selector chooses the table; a Text, QR, Barcode, or Date/time element then binds to one of that table’s fields from the inspector. Fields are not palette items.

`label_bindings` is still written on save so older print jobs keep resolving. Render prefers props and fills any missing keys from the bindings table.

## New generic elements

- **QR code** — payload from static text or a binding. Labels already printed QR; layouts and widget templates can use the same element.
- **Barcode** — Code 128, same binding model.
- **Text autofit** — `autofit` shrinks text to the box. Label rendering already defaulted this on.

## Label compatibility

`GET /api/label-templates/{id}` converts stored templates in memory:

- Alias types (`border`, `divider`, `header`, `qrcode`, …) become the shared wire strings.
- Bindings copy onto widget props when those props are not already bound.
- Conversion is idempotent and does not overwrite later inspector edits.

The first save stores the original widgets and bindings in `options.legacy_label_snapshot`. **Restore original** on the label toolbar PATCHes `{ "rollback_legacy": true }`.

The label canvas is sized in printable dots (DK-1201 is 306×991, swapped to 991×306 at rotation 90). Widget `x/y/w/h` are percentages of that canvas. `font_size` is printer dots; the editor multiplies it by the board scale so on-screen text matches the 1-bit render. The server draws on the same canvas, rotates once onto the printer PNG when rotation is 90, and "Preview with sample" returns the editor orientation. Print jobs stay printer-oriented for the QL raster encoder.

Label-mode defaults for missing text props: Text 21 printer dots and bold, Date/time 19 printer dots and bold. The editor, server preview, and print use the same fallbacks. A saved `font_size` or weight (`bold` / `font_weight` / `fontWeight`) is left unchanged. Elements that never stored those props pick up the new defaults; existing templates are not rewritten.

## Older players

New layout widgets (`line`, `qr`, `barcode`) and optional props (`source`, `autofit`, …) are extra JSON. Older players ignore unknown widget types and unknown properties, so existing layouts keep playing.
