-- Core emergency alerts: manual override now; webhook/CAP/NWS sources later.
-- target_scope leaves room for tags. display_index NULL on a target means all displays.

CREATE TABLE IF NOT EXISTS emergency_alerts (
    id text PRIMARY KEY,
    title text NOT NULL,
    severity text NOT NULL,
    message_json text NOT NULL,
    layout_id text,
    target_scope text NOT NULL,
    target_value text,
    source text NOT NULL DEFAULT 'manual',
    triggered_by text,
    triggered_at text NOT NULL,
    expires_at text,
    cleared_at text,
    cleared_by text,
    priority integer NOT NULL DEFAULT 0,
    version integer NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS idx_emergency_alerts_active
    ON emergency_alerts (cleared_at, expires_at, priority, triggered_at);

CREATE TABLE IF NOT EXISTS emergency_alert_targets (
    alert_id text NOT NULL REFERENCES emergency_alerts(id) ON DELETE CASCADE,
    client_id text NOT NULL,
    display_index integer
);

-- PRIMARY KEY cannot include NULL display_index, so uniqueness treats NULL as -1
-- (all displays on that client).
CREATE UNIQUE INDEX IF NOT EXISTS idx_emergency_alert_targets_unique
    ON emergency_alert_targets (alert_id, client_id, COALESCE(display_index, -1));

CREATE INDEX IF NOT EXISTS idx_emergency_alert_targets_client
    ON emergency_alert_targets (client_id);

CREATE TABLE IF NOT EXISTS emergency_alert_acks (
    alert_id text NOT NULL REFERENCES emergency_alerts(id) ON DELETE CASCADE,
    client_id text NOT NULL,
    display_index integer NOT NULL,
    version integer NOT NULL,
    state text NOT NULL,
    displayed_at text,
    received_at text,
    PRIMARY KEY (alert_id, client_id, display_index)
);

ALTER TABLE clients ADD COLUMN IF NOT EXISTS emergency_capable boolean;
