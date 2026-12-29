-- Latest add-on status reports from player clients. Replaces
-- $SIGNAGE_DATA_DIR/addon-client-status/<sha256(client_id)>.json so this
-- state is covered by pg_dump and available after a cold-standby restore.

CREATE TABLE IF NOT EXISTS client_addon_status (
    client_id text PRIMARY KEY,
    report_json text NOT NULL,
    updated_at text NOT NULL
);
