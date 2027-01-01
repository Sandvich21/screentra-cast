-- Standard printer jobs: PDF documents, sheet cursor, and a longer TTL.
-- Existing QL jobs stay PNG with the current 120 s TTL.

ALTER TABLE printers ADD COLUMN IF NOT EXISTS sheet_cursor BIGINT NOT NULL DEFAULT 0;

ALTER TABLE print_jobs ADD COLUMN IF NOT EXISTS document_kind TEXT NOT NULL DEFAULT 'png';
ALTER TABLE print_jobs ADD COLUMN IF NOT EXISTS start_index BIGINT;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'print_jobs_document_kind_check'
    ) THEN
        ALTER TABLE print_jobs
            ADD CONSTRAINT print_jobs_document_kind_check CHECK (document_kind IN ('png', 'pdf'));
    END IF;
END $$;

ALTER TABLE print_settings ADD COLUMN IF NOT EXISTS standard_job_ttl_seconds BIGINT NOT NULL DEFAULT 600;
