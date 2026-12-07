-- Where an interactive layout's submissions go (Data collection, E-signature
-- form, Google apps). One row per record and destination, so one destination
-- failing never loses or duplicates another, and each can be retried alone.
--
-- `payload_json` holds the translated submission until it is delivered; then
-- it is cleared (the data lives in its destination). Column additions are
-- applied separately on SQLite; keep this file to CREATE statements.

CREATE TABLE IF NOT EXISTS layout_deliveries (
    id TEXT PRIMARY KEY,
    record_id TEXT NOT NULL,
    layout_id TEXT NOT NULL,
    layout_revision BIGINT NOT NULL,
    destination TEXT NOT NULL,
    status TEXT NOT NULL,
    attempts BIGINT NOT NULL DEFAULT 0,
    last_error TEXT,
    result_json TEXT,
    payload_json TEXT NOT NULL,
    next_attempt_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    delivered_at TEXT,
    UNIQUE (record_id, destination)
);
CREATE INDEX IF NOT EXISTS idx_layout_deliveries_due ON layout_deliveries(status, next_attempt_at);
CREATE INDEX IF NOT EXISTS idx_layout_deliveries_layout ON layout_deliveries(layout_id, created_at);

CREATE TABLE IF NOT EXISTS destination_settings (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    updated_by TEXT
);
