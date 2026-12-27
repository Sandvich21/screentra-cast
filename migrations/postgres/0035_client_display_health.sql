-- Per-display watchdog health reported by player heartbeats, plus the
-- admin-controlled static-sign flag. Additive and backwards compatible:
-- existing rows keep NULL health until a current client reports, and
-- watchdog_static defaults to false.

ALTER TABLE client_displays ADD COLUMN IF NOT EXISTS health text;
ALTER TABLE client_displays ADD COLUMN IF NOT EXISTS health_since text;
ALTER TABLE client_displays ADD COLUMN IF NOT EXISTS watchdog_last_recovery text;
ALTER TABLE client_displays ADD COLUMN IF NOT EXISTS watchdog_static boolean NOT NULL DEFAULT false;
ALTER TABLE client_displays ADD COLUMN IF NOT EXISTS watchdog_reason text;
