-- Layout page templates reuse the existing templates table so displays,
-- schedules, publishing, and players never see them as layouts.

ALTER TABLE templates ADD COLUMN IF NOT EXISTS template_type TEXT NOT NULL DEFAULT 'page';
ALTER TABLE templates ADD COLUMN IF NOT EXISTS updated_at TEXT;
UPDATE templates SET updated_at = created_at WHERE updated_at IS NULL OR updated_at = '';
CREATE INDEX IF NOT EXISTS idx_templates_type ON templates(template_type);
