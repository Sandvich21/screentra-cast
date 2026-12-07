-- E-sign add-on, step 3: unpublished edits of a form. The form builder saves
-- work in progress here; Publish writes it as the next template version.
-- Kiosks and layouts only ever see published versions (esign_templates).
-- unpublished = 1 marks a brand-new form that has not been published yet.

CREATE TABLE IF NOT EXISTS esign_template_drafts (
    template_id TEXT PRIMARY KEY,
    definition_json TEXT NOT NULL,
    unpublished BIGINT NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    updated_by TEXT
);
