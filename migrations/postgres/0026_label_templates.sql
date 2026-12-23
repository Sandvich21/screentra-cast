-- Label templates reuse layouts. Existing rows become signage or interactive
-- from the current interactive flag so displays and schedules stay unchanged.

ALTER TABLE layouts ADD COLUMN IF NOT EXISTS kind TEXT NOT NULL DEFAULT 'signage';
UPDATE layouts SET kind = 'interactive' WHERE interactive = true AND (kind IS NULL OR kind = 'signage');
UPDATE layouts SET kind = 'signage' WHERE kind IS NULL OR kind = '';

CREATE TABLE IF NOT EXISTS label_templates (
    layout_id TEXT PRIMARY KEY REFERENCES layouts(id) ON DELETE CASCADE,
    table_id TEXT REFERENCES data_tables(id) ON DELETE SET NULL,
    size_id TEXT REFERENCES label_sizes(id) ON DELETE RESTRICT,
    rotation BIGINT NOT NULL DEFAULT 0,
    length_mode TEXT NOT NULL DEFAULT 'fixed',
    continuous_length_mm DOUBLE PRECISION,
    monochrome_preview BOOLEAN NOT NULL DEFAULT true,
    options_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS label_bindings (
    layout_id TEXT NOT NULL REFERENCES layouts(id) ON DELETE CASCADE,
    widget_id TEXT NOT NULL,
    source TEXT NOT NULL,
    field_id TEXT,
    builtin_key TEXT,
    format TEXT,
    prefix TEXT,
    PRIMARY KEY (layout_id, widget_id)
);

CREATE INDEX IF NOT EXISTS idx_label_bindings_table_field ON label_bindings(field_id);
