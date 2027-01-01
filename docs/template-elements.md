# Shared template elements

Layout widgets, widget templates, layout-page templates, Brother QL labels, and hall-pass badges share one element catalog.

## Registry

The browser catalog is `static/js/element-registry.js`. Each element declares capabilities:

| Capability | Meaning |
| --- | --- |
| `printable` / `labelSafe` | Static 1-bit output (text, rectangle/shape, image, 2D/3D code, date/time) |
| `dataBind` | Content can be static text or a data-table field / built-in, with prefix, suffix, and format |
| `layout` / `page` / `widgetTemplate` / `hallPass` | Which editors may offer the element |
| `live` | Video, camera, weather, and other non-printable feeds |
| `interactive` | Kiosk form controls |

Palettes call `ElementRegistry.forMode(mode)`. Label mode hides live and interactive widgets. When a label is open, the Templates sidebar palette lists only those label elements and uses the same visual builder as widget templates, locked to the printable paper size. Widget-template mode keeps the native visual builder and adds the **2D/3D code** element. Layout mode keeps the existing display widgets and adds 2D/3D code. Dividers use Shape in line mode (`shape_mode: "line"`), with color, thickness, and horizontal/vertical orientation. News Ticker is no longer a separate layout widget: RSS and Atom feeds are an Embed type (`widget_type: webpage`, `web_type: rss`) with the feed URL, scroll speed, font, rotation, and optional `/news-template.html` template. The legacy Labels page is retired; `#labels` and `?page=labels` open Templates → Label. Auto-generate is no longer a UI path; `POST /api/label-templates/auto-generate` remains for API clients.

The server widget-type list stays in `src/widget_registry.rs`. Wire strings are never renamed.

## Data binding

Display and print binding is a property of the element (`props.source`, `field_id`, `field_key`, `builtin_key`, `prefix`, `suffix`, `format`). Kiosk **Saves to field** (`data_field_id` and the Data tab) is unchanged.

The old label field menu is gone. The label toolbar **Data source** selector chooses the table; a Text, 2D/3D code, or Date/time element then binds to one of that table’s fields from the inspector. Fields are not palette items.

`label_bindings` is still written on save so older print jobs keep resolving. Render prefers props and fills any missing keys from the bindings table.

## 2D/3D code

One printable element named **2D/3D code** (`widget_type: code`) replaces the old QR code and Barcode palette items. It is available on labels, layouts, layout pages, widget templates, and hall-pass badges. Payload uses the same `props.source` binding as text: static, a data-table field, or a built-in.

The inspector picks a symbology: QR, Data Matrix, Aztec, PDF417, Code 128, Code 39, EAN-13, UPC-A, or ITF-14. Micro QR is omitted because the server encoder (`rxing`) can decode it but cannot write it. Content is validated per symbology (digit length and check digit for EAN/UPC/ITF-14, Code 39 charset, length limits). Invalid payloads show an inline error and are not drawn.

Personalization: foreground and background colors, optional transparent background, QR error-correction level, quiet zone, and a center logo from the media library on QR, Aztec, and Data Matrix. The label editor inspector shows those same controls. **Choose** opens the image media library (and upload); the URL box remains a fallback and stores the same `/uploads/images/…` reference the Image widget uses. A logo forces QR error correction to H and is capped at 22% of the symbol width, with a quiet pad. 1D codes cannot take a logo.

Scanners need contrast. The editor and the API reject a foreground/background pair whose WCAG contrast is below 4:1, and they reject identical colors. Light-on-dark QR is allowed with a warning, because some scanners fail on inverted symbols. Label paper color comes from the size catalog `color` field (`GET /api/label-sizes` also returns `prints_color`). Unknown or missing color is treated as unsupported. DK-1201 and other `black` rolls, and DK-2251 `black_red` while two-color printing is deferred, print 1-bit black and white: the label editor keeps the color pickers, shows desaturated swatches and “This label prints in black and white”, previews in grayscale, and checks contrast on the grayscale values. A center logo is kept on that path and thresholded to black and white with the same luma weights in the editor and the server raster. The QL raster/pin mapping is unchanged.

In the layout editor, label/template visual builder, and Templates canvas, the selection outline follows the rendered symbol. Resize keeps that aspect from every handle, including the quiet zone. QR and Aztec stay square. Data Matrix uses the size the encoder actually drew, which can be rectangular. 1D codes and PDF417 lock to the drawn bars. Changing symbology, payload, quiet zone, or logo refits the box from the current width and top-left corner. A saved widget whose box does not match the symbol shows the fitted outline in the editor without rewriting the stored size until the next edit. Player and print output stay the same: the symbol is already drawn with its aspect preserved inside the widget box.

On load, stored `qr` and `barcode` widgets convert to `code` with symbology QR or Code 128 (or the barcode’s stored symbology). Conversion is idempotent and keeps bindings, size, and position. The server still renders the old `qr` and `barcode` types, so unsaved legacy labels print the same 1-bit raster. After conversion, default QR and Code 128 output stays raster-identical to the previous drawers.

- **Text autofit** — `autofit` shrinks text to the box. Label rendering already defaulted this on.

## Label compatibility

`GET /api/label-templates/{id}` converts stored templates in memory:

- Alias types (`border`, `divider`, `header`, `qrcode`, …) become the shared wire strings. `line`, `divider`, `rule`, and `separator` become Shape (`rectangle`) with `shape_mode: "line"`.
- Bindings copy onto widget props when those props are not already bound.
- Conversion is idempotent and does not overwrite later inspector edits.

The first save stores the original widgets and bindings in `options.legacy_label_snapshot`. **Restore original** on the label toolbar PATCHes `{ "rollback_legacy": true }`.

The label canvas is sized in printable dots (DK-1201 is 306×991, swapped to 991×306 at rotation 90). Widget `x/y/w/h` are percentages of that canvas. `font_size` is printer dots; the editor multiplies it by the board scale so on-screen text matches the 1-bit render. The server draws on the same canvas, rotates once onto the printer PNG when rotation is 90, and "Preview with sample" returns the editor orientation. Print jobs stay printer-oriented for the QL raster encoder.

The label toolbar **Snap to safe area** toggle snaps dragged or resized element edges to the dashed 4% printable-area guides. It defaults on and is stored as `options.snap_to_safe_area`. Missing values load as on. Grid snap is unchanged. The toggle affects the editor only; preview and print ignore it.

Label-mode defaults for missing text props: Text 21 printer dots and bold, Date/time 19 printer dots and bold. The editor, server preview, and print use the same fallbacks. A saved `font_size` or weight (`bold` / `font_weight` / `fontWeight`) is left unchanged. Elements that never stored those props pick up the new defaults; existing templates are not rewritten.

## Older players

New layout widgets (`code`) and optional props (`source`, `symbology`, `shape_mode`, `autofit`, …) are extra JSON. Older players ignore unknown widget types, so a layout that has been re-saved with `code` needs the updated player page from this server. Unsaved layouts that still store `qr` or `barcode` keep playing on older player pages. The player scripts themselves do not need a client-package update: displays load `player.html` from the server.

RSS / Atom Embed widgets store the feed in `feedUrl` and leave `url` empty. Older player pages and the cached offline renderer iframe `webpage` `url` values, so they show a blank frame instead of raw feed XML. Current `player.js` reads `web_type: rss` and draws the ticker from `/api/news/headlines`.
