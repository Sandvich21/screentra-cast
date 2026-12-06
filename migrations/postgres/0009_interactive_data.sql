-- Interactive data tables: admin-defined tables are metadata (data_tables,
-- data_fields, data_table_versions) and submissions are JSON records keyed by
-- immutable field keys. No runtime DDL is ever generated from user input.
--
-- The part above the "@postgres-only" marker is shared verbatim with SQLite
-- (BIGINT becomes INTEGER there); keep it to portable CREATE statements.

CREATE TABLE IF NOT EXISTS data_tables (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    description TEXT,
    schema_version BIGINT NOT NULL DEFAULT 1,
    retention_days BIGINT,
    pii_level TEXT NOT NULL DEFAULT 'none',
    consent_text TEXT,
    consent_version BIGINT NOT NULL DEFAULT 0,
    source TEXT NOT NULL DEFAULT 'admin',
    template_id TEXT,
    addon_id TEXT,
    archived_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    created_by TEXT
);

CREATE TABLE IF NOT EXISTS data_fields (
    id TEXT PRIMARY KEY,
    table_id TEXT NOT NULL REFERENCES data_tables(id) ON DELETE CASCADE,
    field_key TEXT NOT NULL,
    label TEXT NOT NULL,
    field_type TEXT NOT NULL,
    required BIGINT NOT NULL DEFAULT 0,
    is_unique BIGINT NOT NULL DEFAULT 0,
    default_json TEXT,
    config_json TEXT NOT NULL DEFAULT '{}',
    pii BIGINT NOT NULL DEFAULT 0,
    position BIGINT NOT NULL DEFAULT 0,
    added_in_version BIGINT NOT NULL DEFAULT 1,
    hidden_in_version BIGINT,
    UNIQUE (table_id, field_key)
);
CREATE INDEX IF NOT EXISTS idx_data_fields_table ON data_fields(table_id, position);

CREATE TABLE IF NOT EXISTS data_table_versions (
    table_id TEXT NOT NULL REFERENCES data_tables(id) ON DELETE CASCADE,
    version BIGINT NOT NULL,
    fields_json TEXT NOT NULL,
    change_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    created_by TEXT,
    PRIMARY KEY (table_id, version)
);

CREATE TABLE IF NOT EXISTS data_records (
    id TEXT PRIMARY KEY,
    table_id TEXT NOT NULL REFERENCES data_tables(id),
    schema_version BIGINT NOT NULL,
    layout_id TEXT,
    layout_revision BIGINT,
    values_json TEXT NOT NULL,
    extras_json TEXT,
    client_id TEXT,
    client_address TEXT,
    session_id TEXT,
    consent_version BIGINT,
    collected_at TEXT NOT NULL,
    received_at TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'player',
    verified BIGINT NOT NULL DEFAULT 0,
    legacy_ids TEXT,
    deleted_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_data_records_table_time ON data_records(table_id, received_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_data_records_layout ON data_records(layout_id, layout_revision);

CREATE TABLE IF NOT EXISTS data_unique_keys (
    table_id TEXT NOT NULL,
    field_id TEXT NOT NULL,
    value_hash TEXT NOT NULL,
    record_id TEXT NOT NULL,
    PRIMARY KEY (table_id, field_id, value_hash)
);
CREATE INDEX IF NOT EXISTS idx_data_unique_keys_record ON data_unique_keys(record_id);

CREATE TABLE IF NOT EXISTS layout_data_bindings (
    layout_id TEXT PRIMARY KEY,
    binding_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS layout_field_bindings (
    layout_id TEXT NOT NULL,
    widget_id TEXT NOT NULL,
    table_id TEXT NOT NULL,
    field_id TEXT NOT NULL,
    PRIMARY KEY (layout_id, widget_id)
);
CREATE INDEX IF NOT EXISTS idx_layout_field_bindings_field ON layout_field_bindings(table_id, field_id);

CREATE TABLE IF NOT EXISTS data_audit (
    id TEXT PRIMARY KEY,
    at TEXT NOT NULL,
    actor TEXT,
    action TEXT NOT NULL,
    table_id TEXT,
    target TEXT,
    detail_json TEXT
);
CREATE INDEX IF NOT EXISTS idx_data_audit_table ON data_audit(table_id, at DESC);

CREATE TABLE IF NOT EXISTS data_meta (
    meta_key TEXT PRIMARY KEY,
    meta_value TEXT NOT NULL
);

-- @postgres-only (SQLite applies the same columns with guarded ALTERs in interactive_data.rs)
ALTER TABLE layout_revisions ADD COLUMN IF NOT EXISTS note TEXT;
ALTER TABLE layout_revisions ADD COLUMN IF NOT EXISTS restored_from BIGINT;
ALTER TABLE layout_revisions ADD COLUMN IF NOT EXISTS data_table_id TEXT;
ALTER TABLE layout_revisions ADD COLUMN IF NOT EXISTS data_schema_version BIGINT;
ALTER TABLE interactive_submissions ADD COLUMN IF NOT EXISTS field_key TEXT;
ALTER TABLE interactive_submissions ADD COLUMN IF NOT EXISTS link_id TEXT;
