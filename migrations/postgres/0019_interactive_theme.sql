-- Per-layout interactive theme. NULL means classic (version 0) markup.
ALTER TABLE layouts ADD COLUMN IF NOT EXISTS interactive_theme TEXT;
