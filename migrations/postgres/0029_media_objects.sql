-- Content-hashed media objects, display/legacy aliases, trash metadata, and
-- hash-migration reports. New uploads are stored as "<sha256>.<ext>"; aliases
-- keep the names the dashboard, editor, and old player URLs already use.

CREATE TABLE IF NOT EXISTS media_objects (
    category text NOT NULL,
    stored_name text NOT NULL,
    sha256 text NOT NULL,
    size_bytes bigint NOT NULL,
    content_type text,
    created_at text NOT NULL,
    PRIMARY KEY (category, stored_name)
);
CREATE INDEX IF NOT EXISTS idx_media_objects_sha256
    ON media_objects(category, sha256);

CREATE TABLE IF NOT EXISTS media_aliases (
    category text NOT NULL,
    alias_name text NOT NULL,
    stored_name text NOT NULL,
    display_name text,
    created_at text NOT NULL,
    PRIMARY KEY (category, alias_name)
);
CREATE INDEX IF NOT EXISTS idx_media_aliases_stored
    ON media_aliases(category, stored_name);

CREATE TABLE IF NOT EXISTS media_trash (
    trash_id text PRIMARY KEY,
    category text NOT NULL,
    original_name text NOT NULL,
    stored_name text NOT NULL,
    deleted_at text NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_media_trash_stored
    ON media_trash(category, stored_name);

CREATE TABLE IF NOT EXISTS media_migrations (
    step text PRIMARY KEY,
    completed_at text NOT NULL,
    report_json text NOT NULL
);
