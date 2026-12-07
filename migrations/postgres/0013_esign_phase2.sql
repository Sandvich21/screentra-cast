-- E-sign add-on, phase 2: settings (SMTP, Google sign-in options), emailed
-- links, multi-role signing workflow, and entries from people outside the
-- organization that wait for an emailed confirmation.
--
-- Link and session tokens are stored only as SHA-256 hashes. The SMTP password
-- is not stored here (it lives in a 0600 file beside the seal key).
-- Column additions are applied separately on SQLite; keep this file to CREATE
-- statements plus the marked Postgres-only block.

CREATE TABLE IF NOT EXISTS esign_settings (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    updated_by TEXT
);

CREATE TABLE IF NOT EXISTS esign_links (
    token_hash TEXT PRIMARY KEY,
    purpose TEXT NOT NULL,
    document_id TEXT,
    pending_id TEXT,
    signer_id TEXT,
    email TEXT NOT NULL,
    role_key TEXT,
    uses_left BIGINT NOT NULL DEFAULT 1,
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL,
    created_by TEXT,
    used_at TEXT,
    revoked_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_esign_links_doc ON esign_links(document_id, purpose);

CREATE TABLE IF NOT EXISTS esign_workflow (
    document_id TEXT PRIMARY KEY,
    next_role TEXT,
    state_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS esign_pending_entries (
    id TEXT PRIMARY KEY,
    entry_id TEXT NOT NULL UNIQUE,
    layout_id TEXT NOT NULL,
    client_id TEXT NOT NULL,
    template_id TEXT NOT NULL,
    name TEXT NOT NULL,
    email TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    created_at TEXT NOT NULL,
    confirmed_at TEXT,
    draft_id TEXT,
    document_id TEXT
);
CREATE INDEX IF NOT EXISTS idx_esign_pending_email ON esign_pending_entries(email, created_at);
CREATE INDEX IF NOT EXISTS idx_esign_pending_client ON esign_pending_entries(client_id, created_at);

CREATE TABLE IF NOT EXISTS esign_mail_log (
    id TEXT PRIMARY KEY,
    at TEXT NOT NULL,
    to_email TEXT NOT NULL,
    subject TEXT NOT NULL,
    purpose TEXT NOT NULL,
    document_id TEXT,
    status TEXT NOT NULL,
    error TEXT
);

-- @postgres-only
ALTER TABLE esign_signers ADD COLUMN IF NOT EXISTS kind TEXT;
CREATE INDEX IF NOT EXISTS idx_esign_signers_email ON esign_signers(email);
