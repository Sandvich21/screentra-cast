-- Office printer URI, capabilities, and add-by-IP probe requests.
-- Existing QL rows keep NULL capability fields. Additive only.

ALTER TABLE printers ADD COLUMN IF NOT EXISTS uri TEXT;
ALTER TABLE printers ADD COLUMN IF NOT EXISTS capabilities_json TEXT;
ALTER TABLE printers ADD COLUMN IF NOT EXISTS default_media TEXT;
ALTER TABLE printers ADD COLUMN IF NOT EXISTS cups_queue TEXT;
ALTER TABLE printers ADD COLUMN IF NOT EXISTS color_supported BOOLEAN;
ALTER TABLE printers ADD COLUMN IF NOT EXISTS duplex_supported BOOLEAN;

CREATE TABLE IF NOT EXISTS printer_probe_requests (
    id TEXT PRIMARY KEY,
    client_id TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    host TEXT NOT NULL,
    requested_at TEXT NOT NULL,
    requested_by TEXT,
    completed_at TEXT,
    result_json TEXT
);

CREATE INDEX IF NOT EXISTS idx_printer_probe_client ON printer_probe_requests(client_id, completed_at);
