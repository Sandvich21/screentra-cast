-- Emergency webhook integrations. Secrets are stored as AES-256-GCM ciphertext
-- (wrapping key emergency-webhook.key). HMAC verification needs the original
-- secret, so it cannot be hashed. Nonces are kept for the replay window.

CREATE TABLE IF NOT EXISTS emergency_webhooks (
    id text PRIMARY KEY,
    name text NOT NULL,
    secret_ciphertext text NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    allowed_templates text,
    allowed_actions text NOT NULL DEFAULT '["trigger","clear"]',
    allow_clear_any boolean NOT NULL DEFAULT false,
    default_target_scope text NOT NULL DEFAULT 'all',
    default_target_value text,
    max_priority integer NOT NULL DEFAULT 100,
    created_by text,
    created_at text NOT NULL,
    last_used_at text,
    rotated_at text
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_emergency_webhooks_name
    ON emergency_webhooks (name);

CREATE TABLE IF NOT EXISTS emergency_webhook_nonces (
    webhook_id text NOT NULL REFERENCES emergency_webhooks(id) ON DELETE CASCADE,
    nonce text NOT NULL,
    seen_at text NOT NULL,
    PRIMARY KEY (webhook_id, nonce)
);

CREATE INDEX IF NOT EXISTS idx_emergency_webhook_nonces_seen
    ON emergency_webhook_nonces (seen_at);

ALTER TABLE emergency_alerts ADD COLUMN IF NOT EXISTS external_id text;
ALTER TABLE emergency_alerts ADD COLUMN IF NOT EXISTS webhook_id text;

CREATE UNIQUE INDEX IF NOT EXISTS idx_emergency_alerts_webhook_external
    ON emergency_alerts (webhook_id, external_id)
    WHERE webhook_id IS NOT NULL AND external_id IS NOT NULL;
