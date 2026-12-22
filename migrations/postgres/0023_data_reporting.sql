-- Per-column data reporting: an internal event log and per-table reporting settings.
-- This table is never shown as a user data table and never writes to data_records.

CREATE TABLE IF NOT EXISTS data_report_events (
    id TEXT PRIMARY KEY,
    table_id TEXT NOT NULL,
    field_id TEXT NOT NULL,
    field_key TEXT NOT NULL,
    record_id TEXT,
    submission_id TEXT,
    source TEXT NOT NULL,
    event_kind TEXT NOT NULL,
    value_text TEXT,
    value_norm TEXT,
    value_num DOUBLE PRECISION,
    prev_text TEXT,
    occurred_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_data_report_events_table_id ON data_report_events(table_id);
CREATE INDEX IF NOT EXISTS idx_data_report_events_field_id ON data_report_events(field_id);
CREATE INDEX IF NOT EXISTS idx_data_report_events_table_time ON data_report_events(table_id, occurred_at DESC);
CREATE INDEX IF NOT EXISTS idx_data_report_events_table_field_time ON data_report_events(table_id, field_id, occurred_at DESC);
CREATE UNIQUE INDEX IF NOT EXISTS idx_data_report_events_submission
    ON data_report_events(table_id, field_id, submission_id)
    WHERE submission_id IS NOT NULL;

ALTER TABLE data_tables ADD COLUMN IF NOT EXISTS report_retention_days BIGINT NOT NULL DEFAULT 90;
ALTER TABLE data_tables ADD COLUMN IF NOT EXISTS report_include_admin BIGINT NOT NULL DEFAULT 0;
