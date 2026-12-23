-- Client-attached Brother QL printers discovered over USB.

CREATE TABLE IF NOT EXISTS printers (
    id TEXT PRIMARY KEY,
    client_id TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    connection TEXT NOT NULL DEFAULT 'usb',
    vendor_id TEXT,
    product_id TEXT,
    model TEXT,
    serial TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'offline',
    detected_width_mm BIGINT,
    detected_length_mm BIGINT,
    detected_media_type TEXT,
    detected_size_id TEXT REFERENCES label_sizes(id) ON DELETE SET NULL,
    override_size_id TEXT REFERENCES label_sizes(id) ON DELETE SET NULL,
    auto_cut BOOLEAN NOT NULL DEFAULT true,
    cut_every BIGINT NOT NULL DEFAULT 1,
    default_template_id TEXT,
    scale_to_fit BOOLEAN NOT NULL DEFAULT false,
    enabled BOOLEAN NOT NULL DEFAULT true,
    last_seen TEXT,
    last_error TEXT,
    last_print_result TEXT,
    editor_lite_hint BOOLEAN NOT NULL DEFAULT false,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (client_id, serial)
);

CREATE INDEX IF NOT EXISTS idx_printers_client ON printers(client_id);

CREATE TABLE IF NOT EXISTS printer_scan_requests (
    id TEXT PRIMARY KEY,
    client_id TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    requested_at TEXT NOT NULL,
    requested_by TEXT,
    completed_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_printer_scan_client ON printer_scan_requests(client_id, completed_at);
