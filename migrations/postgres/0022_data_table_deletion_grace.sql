-- Retain explicitly deleted data tables for a 30-day recovery window.
ALTER TABLE data_tables ADD COLUMN IF NOT EXISTS deletion_requested_at TEXT;
