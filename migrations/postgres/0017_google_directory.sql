-- Google Workspace directory sync (additive). The service-account JSON and the
-- unused OAuth client secret are stored only as ciphertext. The wrapping key
-- is a 0600 file in the data directory (google-directory.key), not a column.
-- Old servers ignore these tables. New servers create them on startup.

CREATE TABLE IF NOT EXISTS google_directory_settings (
    id TEXT PRIMARY KEY,
    admin_email TEXT,
    customer TEXT,
    sync_interval_secs BIGINT NOT NULL DEFAULT 900,
    key_ciphertext TEXT,
    client_email TEXT,
    oauth_client_id TEXT,
    oauth_secret_ciphertext TEXT,
    oauth_redirect_host TEXT,
    last_sync_at TEXT,
    last_sync_status TEXT,
    last_sync_error TEXT,
    last_sync_count BIGINT,
    last_test_at TEXT,
    last_test_status TEXT,
    last_test_error TEXT,
    last_test_count BIGINT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS google_directory_users (
    google_id TEXT PRIMARY KEY,
    primary_email TEXT NOT NULL,
    display_name TEXT NOT NULL,
    department TEXT,
    org_unit TEXT,
    synced_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_gdir_users_name_lower ON google_directory_users (lower(display_name));
CREATE INDEX IF NOT EXISTS idx_gdir_users_email_lower ON google_directory_users (lower(primary_email));
