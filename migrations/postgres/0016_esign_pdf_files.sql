-- Signed PDFs move out of the database (0.1.17). New revisions store the sealed PDF as a file named
-- <pdf_sha256>.pdf in the e-sign PDF directory (default <data dir>/esign/pdfs, which server backups include) and
-- record that name in pdf_path, leaving pdf_b64 NULL. Revisions are append-only, so existing rows keep their
-- pdf_b64 copy and stay readable unchanged; readers use pdf_path when it is set and pdf_b64 otherwise.
ALTER TABLE esign_revisions ADD COLUMN IF NOT EXISTS pdf_path TEXT;
ALTER TABLE esign_revisions ALTER COLUMN pdf_b64 DROP NOT NULL;
