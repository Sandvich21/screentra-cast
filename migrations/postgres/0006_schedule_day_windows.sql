ALTER TABLE schedules
    ADD COLUMN IF NOT EXISTS day_windows jsonb NOT NULL DEFAULT '[]'::jsonb;
