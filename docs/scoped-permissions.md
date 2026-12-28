# Scoped permissions and the contributor role

RBAC stays in core: scoped roles, the contributor role, and (in F13) layout approvals. This is not a paid-tier feature.

## Roles

| Role | Global capabilities |
| --- | --- |
| `admin` | Unrestricted. Stored scopes are ignored. |
| `layout-manager` | Layouts, publish, files, fonts, presets, data schema. |
| `operator` | Clients, assignment, displays, schedules, emergency trigger/clear. |
| `viewer` | Read-only dashboard. |
| `contributor` | Upload media and create or edit layouts. Cannot publish, assign layouts, change schedules, manage clients, users, settings, add-ons, or updates, or trigger or clear emergency alerts. |

A contributor publish attempt returns **403** with: `Contributors cannot publish layouts. Layout approvals in F13 will turn this into an approval request.`

## Scopes

Migration `0042_user_scopes` adds `user_scopes(username, scope_type, scope_value)` with `scope_type` in `site`, `building`, `layout_folder`, `client`. Layout folders already exist (`layout_folders` / `layouts.folder_id`). A folder scope includes that folder and every descendant.

`GET /api/me` returns `{ username, role, scopes, capabilities, unrestricted }` so the admin UI can hide controls.

### Matching rules

1. **Admin** ignores scopes.
2. **layout-manager, operator, viewer** with **no** scopes keep today's global behavior. Existing users are unchanged.
3. One or more scopes limit the user to clients and displays that match **any** scope: client id, site tag, or building tag.
4. A layout is in scope when it lives in a scoped folder (or a descendant), or is assigned to an in-scope client or display. A scoped layout-manager or contributor may also open layouts they created (`layouts.created_by`), so a new draft is editable before assignment.
5. **Contributor with no scopes** can only work on layouts they created. They cannot see or command clients.

Out-of-scope item and mutation requests return **403** `out of scope`. List endpoints omit out-of-scope rows.

## Emergency targeting

Trigger and clear stay **admin/operator**. A scoped operator may trigger only for in-scope clients. Target `all` is **expanded** to that operator's in-scope clients (`target_scope` becomes `clients`) rather than rejected, so a site operator can still raise an alert for their site. Clearing is allowed only when every targeted client is in scope. A scoped operator cannot clear an alert whose target is `all`.

## Audit

Creating or replacing a user's scopes writes `audit_events.event_type = user.scopes` with the new scope list in `detail`.
