-- Client update rings, stored signed client releases, and rollout state.
-- Additive: existing clients default to the stable ring, and servers with no
-- rollouts keep serving the single static installer.

ALTER TABLE clients ADD COLUMN IF NOT EXISTS update_ring text NOT NULL DEFAULT 'stable';

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'clients_update_ring_check'
    ) THEN
        ALTER TABLE clients
            ADD CONSTRAINT clients_update_ring_check
            CHECK (update_ring IN ('canary', 'stable', 'pinned'));
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_clients_update_ring ON clients (update_ring);

CREATE TABLE IF NOT EXISTS client_releases (
    id text PRIMARY KEY,
    version text NOT NULL,
    release_tag text NOT NULL,
    sha256 text NOT NULL,
    artifact_path text NOT NULL,
    signature_path text NOT NULL,
    uploaded_at text NOT NULL,
    uploaded_by text,
    notes text
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_client_releases_sha256 ON client_releases (sha256);
CREATE INDEX IF NOT EXISTS idx_client_releases_uploaded_at ON client_releases (uploaded_at DESC);

CREATE TABLE IF NOT EXISTS client_rollouts (
    id text PRIMARY KEY,
    release_id text NOT NULL REFERENCES client_releases(id),
    ring text NOT NULL DEFAULT 'canary',
    state text NOT NULL,
    started_at text,
    bake_until text,
    batch_percent integer NOT NULL DEFAULT 0,
    site_filter text,
    building_filter text,
    paused_reason text,
    created_by text,
    updated_at text NOT NULL,
    CONSTRAINT client_rollouts_ring_check CHECK (ring IN ('canary', 'stable', 'pinned')),
    CONSTRAINT client_rollouts_state_check CHECK (
        state IN ('draft', 'canary', 'baking', 'rolling', 'paused', 'completed', 'cancelled')
    ),
    CONSTRAINT client_rollouts_batch_percent_check CHECK (batch_percent >= 0 AND batch_percent <= 100)
);

CREATE INDEX IF NOT EXISTS idx_client_rollouts_state ON client_rollouts (state);
CREATE INDEX IF NOT EXISTS idx_client_rollouts_release ON client_rollouts (release_id);
