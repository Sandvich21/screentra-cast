-- Optional publish and expiry windows for layouts and layout-set entries.
-- Timestamps are stored as UTC RFC 3339 text. NULL means no bound.

ALTER TABLE layouts ADD COLUMN IF NOT EXISTS publish_at text;
ALTER TABLE layouts ADD COLUMN IF NOT EXISTS expires_at text;
ALTER TABLE layout_set_entries ADD COLUMN IF NOT EXISTS publish_at text;
ALTER TABLE layout_set_entries ADD COLUMN IF NOT EXISTS expires_at text;
