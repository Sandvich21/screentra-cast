-- Persist the latest player update/rollback result and a bounded attempt log.
-- Additive: older clients omit last_update_result, and older servers ignore it.

ALTER TABLE clients ADD COLUMN IF NOT EXISTS last_update_result text;
ALTER TABLE clients ADD COLUMN IF NOT EXISTS last_update_result_at text;

CREATE TABLE IF NOT EXISTS client_update_attempts (
    id text PRIMARY KEY,
    client_id text NOT NULL,
    rollout_id text,
    release_id text,
    command_id text,
    ok boolean,
    verified boolean,
    rolled_back boolean NOT NULL DEFAULT false,
    from_version text,
    attempted_version text,
    reason text,
    reported_at text NOT NULL,
    result_json text NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_client_update_attempts_client
    ON client_update_attempts (client_id, reported_at DESC);
CREATE INDEX IF NOT EXISTS idx_client_update_attempts_rollout
    ON client_update_attempts (rollout_id, reported_at DESC);
CREATE INDEX IF NOT EXISTS idx_clients_last_update_result_at
    ON clients (last_update_result_at);
