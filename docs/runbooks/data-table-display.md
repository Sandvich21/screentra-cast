# Data-table display

Use **Data-table display** in the Widgets or Interactive Widgets palette to put a read-only view of an existing Data Table on a screen.

1. In the widget’s **Properties**, open the **Data** section and select a table.
2. Tick the columns to display. You can show one column or several, up to 12.
3. Select a **Filter column**, choose **Equals** or **Contains**, and enter a nonempty **Filter value**. The filter column does not have to be displayed. Matching is case-insensitive; **Contains** treats the value as literal text.
4. Open **Browser Preview** to check the saved draft, then **Publish** to apply the configuration on assigned displays.

For example, show **Asset** and **Room** from an inventory table, filtered to **Status equals Ready**. Viewers see Asset and Room, not Status or any other column.

The widget shows up to 25 matching rows, most recent first. An online player refreshes the widget about every 30 seconds. Hidden and personal fields cannot be displayed or used as filters, sensitive tables are not available, and deleted rows are excluded. No row data is stored for offline display; the cached player shows a connection-required message instead.
