-- Uploaded player diagnostics bundles (pull_logs). Additive: existing
-- dashboard /api/clients/diagnostics files and client_command_log stay unchanged.

CREATE TABLE IF NOT EXISTS client_diagnostics_bundles (
    bundle_id text PRIMARY KEY,
    client_id text NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    command_id text,
    filename text NOT NULL,
    size_bytes bigint NOT NULL,
    sha256 text NOT NULL,
    created_at text NOT NULL,
    expires_at text NOT NULL,
    requested_by text
);

CREATE INDEX IF NOT EXISTS idx_client_diagnostics_bundles_client_created
    ON client_diagnostics_bundles (client_id, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_client_diagnostics_bundles_expires
    ON client_diagnostics_bundles (expires_at);
