-- Admin color toggle for standard printers that report color support.
-- Existing rows keep color enabled. QL printers ignore this flag.

ALTER TABLE printers ADD COLUMN IF NOT EXISTS print_color BOOLEAN NOT NULL DEFAULT true;
