-- Widget-level RTSP camera passwords. Layout JSON never stores the password;
-- this table holds AES-256-GCM ciphertext keyed by layout and widget.

CREATE TABLE IF NOT EXISTS camera_widget_secrets (
    layout_id TEXT NOT NULL,
    widget_id TEXT NOT NULL,
    password_ciphertext TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (layout_id, widget_id)
);
