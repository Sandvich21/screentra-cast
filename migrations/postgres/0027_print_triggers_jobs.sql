-- Print triggers, dedicated job queue (not client_commands), and retention settings.

CREATE TABLE IF NOT EXISTS print_triggers (
    id TEXT PRIMARY KEY,
    layout_id TEXT NOT NULL REFERENCES layouts(id) ON DELETE CASCADE,
    template_id TEXT NOT NULL REFERENCES layouts(id) ON DELETE CASCADE,
    event TEXT NOT NULL DEFAULT 'submit',
    target TEXT NOT NULL DEFAULT 'same_client',
    printer_id TEXT REFERENCES printers(id) ON DELETE SET NULL,
    copies BIGINT NOT NULL DEFAULT 1,
    enabled BOOLEAN NOT NULL DEFAULT true,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_print_triggers_layout ON print_triggers(layout_id, event);

CREATE TABLE IF NOT EXISTS print_jobs (
    id TEXT PRIMARY KEY,
    printer_id TEXT REFERENCES printers(id) ON DELETE SET NULL,
    client_id TEXT REFERENCES clients(id) ON DELETE SET NULL,
    template_id TEXT,
    table_id TEXT,
    record_id TEXT,
    trigger TEXT NOT NULL,
    reprint_of TEXT,
    copies BIGINT NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'queued',
    attempts BIGINT NOT NULL DEFAULT 0,
    error_code TEXT,
    error_text TEXT,
    raster_path TEXT,
    raster_sha256 TEXT,
    requested_by TEXT,
    kiosk_token_hash TEXT,
    kiosk_token_expires_at TEXT,
    local_route BOOLEAN NOT NULL DEFAULT false,
    created_at TEXT NOT NULL,
    claimed_at TEXT,
    finished_at TEXT,
    expires_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_print_jobs_printer_status ON print_jobs(printer_id, status, created_at);
CREATE INDEX IF NOT EXISTS idx_print_jobs_client_status ON print_jobs(client_id, status, created_at);
CREATE INDEX IF NOT EXISTS idx_print_jobs_created ON print_jobs(created_at);

CREATE TABLE IF NOT EXISTS print_settings (
    id BIGINT PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    image_retain_hours BIGINT NOT NULL DEFAULT 0,
    history_retain_days BIGINT NOT NULL DEFAULT 30,
    mismatch_hold BOOLEAN NOT NULL DEFAULT true,
    job_ttl_seconds BIGINT NOT NULL DEFAULT 120,
    updated_at TEXT NOT NULL
);

INSERT INTO print_settings (id, image_retain_hours, history_retain_days, mismatch_hold, job_ttl_seconds, updated_at)
VALUES (1, 0, 30, true, 120, '1970-01-01T00:00:00Z')
ON CONFLICT (id) DO NOTHING;
