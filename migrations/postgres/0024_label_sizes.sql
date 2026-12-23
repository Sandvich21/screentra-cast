-- Built-in Brother DK label sizes for the QL-800, plus admin-added custom sizes.
-- Additive: existing tables are unchanged.

CREATE TABLE IF NOT EXISTS label_sizes (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    dk_code TEXT,
    kind TEXT NOT NULL,
    width_mm DOUBLE PRECISION NOT NULL,
    length_mm DOUBLE PRECISION,
    default_length_mm DOUBLE PRECISION,
    dots_total_w BIGINT NOT NULL,
    dots_total_l BIGINT NOT NULL,
    printable_w BIGINT NOT NULL,
    printable_l BIGINT NOT NULL,
    margin_top BIGINT NOT NULL DEFAULT 0,
    margin_bottom BIGINT NOT NULL DEFAULT 0,
    margin_left BIGINT NOT NULL DEFAULT 0,
    margin_right BIGINT NOT NULL DEFAULT 0,
    color TEXT NOT NULL DEFAULT 'black',
    builtin BOOLEAN NOT NULL DEFAULT false,
    verified BOOLEAN NOT NULL DEFAULT false,
    notes TEXT,
    archived_at TEXT,
    created_by TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_label_sizes_dk ON label_sizes(dk_code);
CREATE INDEX IF NOT EXISTS idx_label_sizes_kind ON label_sizes(kind);
