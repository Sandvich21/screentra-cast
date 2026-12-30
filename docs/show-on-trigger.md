# Show on Trigger

Every layout widget can hide or show itself from a **Show on Trigger** section in the layout editor. The section is off by default, so existing layouts stay unchanged.

## Time trigger

Players evaluate time rules locally with their own clock, converted into the **server time zone**. That is the same clock layout schedules use (`chrono::Local` on the server). Offline players keep working.

- **Show** or **Hide** while the trigger is active. Outside the window the opposite applies.
- **Every day:** on time, off time, and optional days of the week. A window that crosses midnight stays active after midnight. Day selection applies to the day the window starts.
- **Duration:** start at a chosen date and time, or immediately when the layout is saved, then revert after the given hours and minutes.

## Data-table condition

A condition builder compares a table field (table, row selector, column) with a constant or another table field. Operators: `=`, `!=`, `>`, `>=`, `<`, `<=`, contains, is empty / is not empty, true / false. Rules group with AND/OR and may reference more than one table. Sum, count, and difference of numeric fields are structured calculations; there is no arbitrary code evaluation.

Players fetch a snapshot of the referenced non-personal fields from `GET /api/data/display/triggers`, scoped to the assigned display and published layout. Record, import, archive, and schema writes invalidate the matching layout caches and `pg_notify` so displays refresh promptly. The player also re-reads the snapshot every few seconds.

If table data cannot be evaluated (missing table or row, player offline), the widget keeps its last known state and defaults to shown. Deleting or renaming a referenced table or column does not break the layout: the editor shows a warning and the player falls back to that default.

## Combining and compatibility

If both a time trigger and a data condition are set, the widget shows only when both allow it.

The config lives in `widget.props.show_on_trigger`. Older players ignore unknown widget properties and keep the widget visible. Layout payloads are ordinary JSON; they are not pending device commands, so the older players' strict pending-command field allowlist does not apply.

Contributors can set time triggers. Data-table conditions require permission to view data tables. Layout save, publish, scoped roles, and the approval workflow stay the same.
