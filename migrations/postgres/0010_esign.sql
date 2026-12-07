-- E-sign forms add-on (phase 1). Every table is owned by the add-on and
-- prefixed esign_, so the module can be lifted into a standalone program with
-- its data. Signed revisions are append-only: the server never UPDATEs or
-- DELETEs esign_revisions or esign_audit rows.
--
-- Shared verbatim with SQLite (BIGINT becomes INTEGER there); keep it to
-- portable CREATE statements.

CREATE TABLE IF NOT EXISTS esign_templates (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    version BIGINT NOT NULL DEFAULT 1,
    definition_json TEXT NOT NULL,
    builtin BIGINT NOT NULL DEFAULT 0,
    archived_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS esign_template_versions (
    template_id TEXT NOT NULL REFERENCES esign_templates(id),
    version BIGINT NOT NULL,
    definition_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    created_by TEXT,
    PRIMARY KEY (template_id, version)
);

CREATE TABLE IF NOT EXISTS esign_signers (
    id TEXT PRIMARY KEY,
    code TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    email TEXT,
    pin_hash TEXT,
    card_hash TEXT UNIQUE,
    active BIGINT NOT NULL DEFAULT 1,
    failed_attempts BIGINT NOT NULL DEFAULT 0,
    locked_until TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS esign_kiosks (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    idle_seconds BIGINT NOT NULL DEFAULT 60,
    template_ids_json TEXT,
    created_at TEXT NOT NULL,
    created_by TEXT,
    revoked_at TEXT
);

CREATE TABLE IF NOT EXISTS esign_sessions (
    token_hash TEXT PRIMARY KEY,
    signer_id TEXT NOT NULL REFERENCES esign_signers(id),
    origin TEXT NOT NULL,
    method TEXT NOT NULL,
    created_at TEXT NOT NULL,
    last_seen_at TEXT NOT NULL,
    idle_seconds BIGINT NOT NULL,
    ended_at TEXT
);

CREATE TABLE IF NOT EXISTS esign_documents (
    id TEXT PRIMARY KEY,
    template_id TEXT NOT NULL REFERENCES esign_templates(id),
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    signer_id TEXT NOT NULL REFERENCES esign_signers(id),
    status TEXT NOT NULL DEFAULT 'signed',
    current_revision BIGINT NOT NULL DEFAULT 1,
    period TEXT,
    amount TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_esign_documents_kind ON esign_documents(kind, updated_at);
CREATE INDEX IF NOT EXISTS idx_esign_documents_signer ON esign_documents(signer_id, period);

CREATE TABLE IF NOT EXISTS esign_revisions (
    document_id TEXT NOT NULL REFERENCES esign_documents(id),
    revision BIGINT NOT NULL,
    template_version BIGINT NOT NULL,
    content_json TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    pdf_sha256 TEXT NOT NULL UNIQUE,
    pdf_b64 TEXT NOT NULL,
    seal_alg TEXT NOT NULL,
    seal_key TEXT NOT NULL,
    seal_sig TEXT NOT NULL,
    signer_id TEXT NOT NULL,
    signed_at TEXT NOT NULL,
    client_ip TEXT,
    user_agent TEXT,
    origin TEXT NOT NULL,
    reason TEXT,
    PRIMARY KEY (document_id, revision)
);

CREATE TABLE IF NOT EXISTS esign_keys (
    fingerprint TEXT PRIMARY KEY,
    alg TEXT NOT NULL,
    public_b64 TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS esign_audit (
    id TEXT PRIMARY KEY,
    at TEXT NOT NULL,
    actor TEXT,
    action TEXT NOT NULL,
    document_id TEXT,
    signer_id TEXT,
    origin TEXT,
    client_ip TEXT,
    detail_json TEXT
);
CREATE INDEX IF NOT EXISTS idx_esign_audit_doc ON esign_audit(document_id, at);
