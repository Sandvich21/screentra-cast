-- Directory tables are admin-maintained lists (CSV import and hand edits).
-- Kiosk submission tables stay kind 'submissions' and keep today's behavior.
-- key_field_id is the unique column a directory table upserts on.

ALTER TABLE data_tables ADD COLUMN IF NOT EXISTS kind TEXT NOT NULL DEFAULT 'submissions';
ALTER TABLE data_tables ADD COLUMN IF NOT EXISTS key_field_id TEXT;

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'data_tables_kind_check') THEN
        ALTER TABLE data_tables
            ADD CONSTRAINT data_tables_kind_check CHECK (kind IN ('submissions', 'directory'));
    END IF;
END $$;
