-- Printer kind for Brother QL versus later office/standard printers.
-- Existing rows become ql. The current QL USB raster path is unchanged.
-- Additive: no drops, no rewrite of live printer settings.

ALTER TABLE printers ADD COLUMN IF NOT EXISTS kind TEXT NOT NULL DEFAULT 'ql';

UPDATE printers SET kind = 'ql' WHERE kind IS NULL OR btrim(kind) = '';

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'printers_kind_check'
    ) THEN
        ALTER TABLE printers
            ADD CONSTRAINT printers_kind_check CHECK (kind IN ('ql', 'standard'));
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_printers_kind ON printers(kind);
