# Data table

Use **Data table** in the Widgets or Interactive Widgets palette to put a spreadsheet view of an existing Data Table on a screen. Tick **Display only** when the kiosk should only show rows. Leave it unchecked on an interactive layout when viewers should tap a cell to edit it, select a row, or use the widget’s interactive data links.

1. In the widget’s **Properties**, open the **Data** section, set **Display only** if needed, and select a table.
2. Tick the columns to display. Newly ticked columns are added at the end. Use **▲** / **▼** to change the displayed order. You can show one column or several, up to 12.
3. On the Widget tab, set **Background color**, **Header background**, **Header text color**, **Alternating row color**, **Gridline color**, **Text color**, **Opacity (%)**, **Font size (px)**, and **Font Family**. Leave a color unset to keep the default Excel-style sheet. Leave font size blank to scale with the widget. These styling options apply to Display only tables as well.
4. For an interactive **Data table** with Display only unchecked, optionally untick **Editable on kiosk** on columns that should stay locked. If every displayed column stays ticked, or the setting is left empty, all displayed columns remain editable.
5. For displayed **Date** or **Date & time** columns, open **Date & time format**. The default **As stored (ISO)** keeps the raw timestamp. Other presets include `12/23/2026 7:35 AM`, `7:35 AM`, `Dec 23, 7:35 AM`, and date-only forms, plus a custom pattern with a live example. Choose **Display local time**, **Server time zone**, or **UTC**. Formatting changes the screen only; the table still stores ISO-8601. On an interactive Data table, tapping a date/time cell edits the stored value, not the formatted text.
6. Select a **Filter column**, choose **Equals** or **Contains**, and enter a nonempty **Filter value**. The filter column does not have to be displayed. Matching is case-insensitive; **Contains** treats the value as literal text.
7. Open **Browser Preview** to check the saved draft, then **Publish** to apply the configuration on assigned displays.

For example, show **Asset** and **Room** from an inventory table, filtered to **Status equals Ready**. Viewers see Asset and Room, not Status or any other column.

The widget shows up to 25 matching rows, most recent first, in an Excel-style grid with cell borders, a sticky header, and alternating row shading. A **Display only** table never shows editors, does not select rows, and does not offer interactive data links. An interactive **Data table** looks like the same grid until a user taps an editable cell; Enter, blur, or a drop-down/checkbox change saves that one column, and Escape cancels. An online player refreshes the widget about every 30 seconds. Hidden and personal fields cannot be displayed or used as filters, sensitive tables are not available, and deleted rows are excluded. No row data is stored for offline display; the cached player shows a connection-required message instead.

Saved layouts keep the stored type `data-table-display`. Migration `0050_data_table_display_only` marks former Data-table display widgets as Display only.
