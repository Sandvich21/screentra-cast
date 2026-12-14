-- Open kiosk entries (additive). A sign-in stays open (closed_at IS NULL) until a
-- sign-out form that is mapped to it closes the row. Existing inserts omit the
-- column, so older rows and the 0.1.21 server stay valid.

ALTER TABLE data_records ADD COLUMN IF NOT EXISTS closed_at TEXT;
CREATE INDEX IF NOT EXISTS idx_data_records_open_collected ON data_records (table_id, collected_at);
