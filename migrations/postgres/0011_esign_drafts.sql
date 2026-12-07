-- E-sign add-on, step 2: signer groups (who may sign which form), kiosk to
-- display-client links, and unsigned drafts filled from interactive layouts.
-- Drafts are working copies, not records: they change as rows arrive and are
-- sealed into esign_documents/esign_revisions when signed (or finalized
-- without a signature when the layout binding says so). Every layout
-- submission is kept once in esign_layout_entries, keyed by the player's
-- client UUID, which makes offline replays idempotent.
--
-- Column additions are applied separately on SQLite (no IF NOT EXISTS there);
-- keep this file to CREATE statements plus the marked Postgres-only block.

CREATE TABLE IF NOT EXISTS esign_drafts (
    id TEXT PRIMARY KEY,
    template_id TEXT NOT NULL REFERENCES esign_templates(id),
    template_version BIGINT NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    signer_id TEXT NOT NULL REFERENCES esign_signers(id),
    period TEXT,
    status TEXT NOT NULL DEFAULT 'open',
    -- "template|signer|period" while an append-row draft is open, else NULL:
    -- at most one open timesheet per person and period.
    open_key TEXT UNIQUE,
    content_json TEXT NOT NULL,
    signature_required BIGINT NOT NULL DEFAULT 1,
    source_layout_id TEXT,
    source_json TEXT,
    version BIGINT NOT NULL DEFAULT 1,
    document_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_esign_drafts_open ON esign_drafts(template_id, signer_id, period, status);

CREATE TABLE IF NOT EXISTS esign_layout_entries (
    id TEXT PRIMARY KEY,
    draft_id TEXT,
    document_id TEXT,
    template_id TEXT NOT NULL,
    layout_id TEXT NOT NULL,
    layout_revision BIGINT,
    client_id TEXT NOT NULL,
    signer_id TEXT NOT NULL,
    identity_method TEXT NOT NULL,
    row_index BIGINT,
    values_json TEXT NOT NULL,
    collected_at TEXT NOT NULL,
    received_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_esign_layout_entries_draft ON esign_layout_entries(draft_id);

-- @postgres-only
ALTER TABLE esign_signers ADD COLUMN IF NOT EXISTS groups_json TEXT;
ALTER TABLE esign_kiosks ADD COLUMN IF NOT EXISTS client_id TEXT;
