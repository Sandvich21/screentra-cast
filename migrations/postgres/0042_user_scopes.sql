-- Scoped permissions and the contributor role (Phase 4 F12).
-- RBAC stays in core: scoped roles, contributor, and (later) approvals.
--
-- user_scopes rows limit a non-admin user to matching clients, displays, and
-- layouts. No rows means today's global behavior for layout-manager, operator,
-- and viewer. Admin ignores scopes. Contributor with no scopes may only work
-- on layouts they created (layouts.created_by).
--
-- layout_folder is a real grouping: layouts.folder_id and layout_folders exist.
-- A folder scope includes that folder and every descendant folder.

CREATE TABLE IF NOT EXISTS user_scopes (
    username text NOT NULL REFERENCES users(username) ON UPDATE CASCADE ON DELETE CASCADE,
    scope_type text NOT NULL CHECK (scope_type IN ('site', 'building', 'layout_folder', 'client')),
    scope_value text NOT NULL,
    PRIMARY KEY (username, scope_type, scope_value)
);

CREATE INDEX IF NOT EXISTS idx_user_scopes_username ON user_scopes(username);

ALTER TABLE layouts ADD COLUMN IF NOT EXISTS created_by text;
