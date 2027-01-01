-- Page and Avery-style sheet geometry for office printers.
-- DK rolls keep the existing label_sizes columns; the new fields stay NULL.
-- Additive: no drops and no rewrite of DK rows.

ALTER TABLE label_sizes ADD COLUMN IF NOT EXISTS page_size TEXT;
ALTER TABLE label_sizes ADD COLUMN IF NOT EXISTS page_width_mm DOUBLE PRECISION;
ALTER TABLE label_sizes ADD COLUMN IF NOT EXISTS page_length_mm DOUBLE PRECISION;
ALTER TABLE label_sizes ADD COLUMN IF NOT EXISTS sheet_rows BIGINT;
ALTER TABLE label_sizes ADD COLUMN IF NOT EXISTS sheet_columns BIGINT;
ALTER TABLE label_sizes ADD COLUMN IF NOT EXISTS pitch_x_mm DOUBLE PRECISION;
ALTER TABLE label_sizes ADD COLUMN IF NOT EXISTS pitch_y_mm DOUBLE PRECISION;
ALTER TABLE label_sizes ADD COLUMN IF NOT EXISTS page_margin_top_mm DOUBLE PRECISION;
ALTER TABLE label_sizes ADD COLUMN IF NOT EXISTS page_margin_left_mm DOUBLE PRECISION;
