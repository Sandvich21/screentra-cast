-- Hall pass add-on tables. Created on every install; unused until screentra.hall-pass is enabled.

CREATE TABLE IF NOT EXISTS hall_pass_destinations (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    room_label TEXT NOT NULL DEFAULT '',
    capacity BIGINT NOT NULL DEFAULT 2,
    expected_minutes BIGINT NOT NULL DEFAULT 10,
    has_kiosk BIGINT NOT NULL DEFAULT 0,
    enabled BIGINT NOT NULL DEFAULT 1,
    map_file TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS hall_pass_templates (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    preset TEXT NOT NULL DEFAULT 'santek_se0420c1',
    width BIGINT NOT NULL DEFAULT 400,
    height BIGINT NOT NULL DEFAULT 300,
    color_mode TEXT NOT NULL DEFAULT 'bw',
    dither BIGINT NOT NULL DEFAULT 0,
    identifier_mode TEXT NOT NULL DEFAULT 'first_last_initial',
    show_qr BIGINT NOT NULL DEFAULT 1,
    widgets_json TEXT NOT NULL DEFAULT '[]',
    idle_widgets_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS hall_pass_passes (
    id TEXT PRIMARY KEY,
    pass_code TEXT NOT NULL,
    student_name TEXT NOT NULL,
    destination_id TEXT NOT NULL REFERENCES hall_pass_destinations(id),
    origin_room TEXT NOT NULL DEFAULT '',
    template_id TEXT,
    status TEXT NOT NULL,
    issued_at TEXT NOT NULL,
    arrived_at TEXT,
    returned_at TEXT,
    cancelled_at TEXT,
    expected_return_at TEXT NOT NULL,
    override_capacity BIGINT NOT NULL DEFAULT 0,
    writer_transport TEXT NOT NULL DEFAULT 'none_download',
    issued_by TEXT,
    closed_by TEXT,
    notes TEXT
);

CREATE INDEX IF NOT EXISTS idx_hall_pass_passes_status ON hall_pass_passes(status);
CREATE INDEX IF NOT EXISTS idx_hall_pass_passes_dest ON hall_pass_passes(destination_id, status);
CREATE INDEX IF NOT EXISTS idx_hall_pass_passes_issued ON hall_pass_passes(issued_at);

CREATE TABLE IF NOT EXISTS hall_pass_settings (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
