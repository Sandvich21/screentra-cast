# Data-table deletion

Only server admins can schedule table deletion. In Data Tables, open a table and choose **Delete table…**; type its exact name to confirm. The server archives it immediately and retains its definition and records for 30 days.

During the grace period, the table is unavailable for new writes. In **Archived**, choose **Restore table** to cancel deletion and restore the table. After 30 days, background maintenance permanently removes the table, its fields, records, unique-value entries, and table bindings. This cleanup is automatic and runs at the maintenance interval; an expired table may remain visible briefly until the next run.

Explicit **Archive** remains a reversible archive without an automatic deletion timer. A scheduled deletion also proceeds if a published layout still references the table; update or unpublish such layouts before the grace period ends to avoid broken submissions or lookups.
