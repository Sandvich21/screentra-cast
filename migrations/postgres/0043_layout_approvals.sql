-- Layout approval workflow (Phase 4 F13).
-- Approvals stay in core. A matching setting with require_approval = true
-- queues publish for non-admin publishers. Contributors always queue.
--
-- Matching is OR: global, the layout folder or any ancestor, or a client /
-- display the layout is assigned to (client id, site tag, or building tag).
-- A new submit supersedes every pending request for that layout.
-- Layout-managers cannot approve their own request; admin can.

CREATE TABLE IF NOT EXISTS layout_approval_settings (
    scope_type text NOT NULL CHECK (scope_type IN ('global', 'site', 'building', 'layout_folder', 'client')),
    scope_value text NOT NULL,
    require_approval boolean NOT NULL DEFAULT false,
    PRIMARY KEY (scope_type, scope_value)
);

CREATE TABLE IF NOT EXISTS layout_approval_requests (
    id text PRIMARY KEY,
    layout_id text NOT NULL REFERENCES layouts(id) ON DELETE CASCADE,
    revision_snapshot jsonb NOT NULL,
    note text,
    submitted_by text NOT NULL,
    submitted_at text NOT NULL,
    status text NOT NULL CHECK (status IN ('pending', 'approved', 'rejected', 'withdrawn', 'superseded')),
    decided_by text,
    decided_at text,
    comment text,
    published_revision_id bigint
);

CREATE INDEX IF NOT EXISTS idx_layout_approval_requests_status
    ON layout_approval_requests(status);
CREATE INDEX IF NOT EXISTS idx_layout_approval_requests_layout_id
    ON layout_approval_requests(layout_id);
CREATE INDEX IF NOT EXISTS idx_layout_approval_requests_status_layout
    ON layout_approval_requests(status, layout_id);
