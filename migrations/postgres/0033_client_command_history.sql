-- Durable per-client command history. The existing client_commands table stays
-- the single-command delivery slot so older players keep polling one pending
-- command. New servers record every issued command here, including TTL,
-- delivery, and result correlation.

CREATE TABLE IF NOT EXISTS client_command_log (
    id text PRIMARY KEY,
    client_id text NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    action text NOT NULL,
    payload text,
    requested_by text,
    requested_at text NOT NULL,
    expires_at text NOT NULL,
    delivered_at text,
    finished_at text,
    ok boolean,
    result_json text
);

CREATE INDEX IF NOT EXISTS idx_client_command_log_client_requested
    ON client_command_log (client_id, requested_at DESC);

CREATE INDEX IF NOT EXISTS idx_client_command_log_pending
    ON client_command_log (client_id, requested_at ASC, id ASC)
    WHERE finished_at IS NULL;

-- Carry any command already sitting in the legacy slot into history so an
-- upgrade does not drop in-flight work. expires_at uses the legacy 180s TTL.
INSERT INTO client_command_log (
    id, client_id, action, payload, requested_by, requested_at, expires_at
)
SELECT
    md5(client_id || ':' || requested_at || ':' || action || ':' || COALESCE(payload, '')),
    client_id,
    action,
    payload,
    requested_by,
    requested_at,
    to_char(
        (requested_at::timestamptz + interval '180 seconds') AT TIME ZONE 'UTC',
        'YYYY-MM-DD"T"HH24:MI:SS"Z"'
    )
FROM client_commands
ON CONFLICT (id) DO NOTHING;
