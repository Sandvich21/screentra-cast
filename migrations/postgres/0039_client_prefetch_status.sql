-- Persist the latest player media-prefetch staging report.
-- Additive: older clients omit prefetch, and older servers ignore it.

ALTER TABLE clients ADD COLUMN IF NOT EXISTS prefetch_status text;
ALTER TABLE clients ADD COLUMN IF NOT EXISTS prefetch_status_at text;

CREATE INDEX IF NOT EXISTS idx_clients_prefetch_status_at
    ON clients (prefetch_status_at);
