# Layout approvals

Layout approvals stay in core. They are not a paid-tier feature.

Migration `0043_layout_approvals` adds `layout_approval_settings` and `layout_approval_requests`.

## When publish is queued

Approval is required for a layout when **any** matching setting has `require_approval = true`. Matching is OR:

1. `global` (`scope_value` is `*`)
2. the layout's folder, or any ancestor folder
3. a client or display the layout is assigned to, by client id, site tag, or building tag

A **contributor** publish always becomes an approval request, even when no setting requires one.

A **layout-manager** (or other non-admin publisher) publish creates a pending request instead of a revision when approval is required for that layout. With no matching required setting, publish still writes a revision as before.

An **admin** publishes directly. `POST /api/layouts/{id}/publish` accepts optional `"request_approval": true` to queue the admin publish anyway.

Queued publish returns **202** with the request. Direct publish still returns **200** with the revision.

## Queue rules

- A new submit **supersedes every pending request for that layout**, so the queue holds one candidate snapshot.
- The submitter can withdraw their own pending request.
- Approve and reject are available to admin and to layout-managers whose scope covers the layout.
- A layout-manager **cannot approve their own request**. Admin can.
- Reject requires a comment.
- Approve publishes the submitted snapshot through `publish_layout_revision`. `published_by` is the approver. The revision note names the request and submitter. `published_revision_id` is stored on the request.
- If the draft changed after submit, approve still publishes the snapshot as submitted and says so in the response.
- `publish_at` / `expires_at` travel with the snapshot and are written back onto the layout row on approve.

## API

| Method | Path | Who |
| --- | --- | --- |
| `GET` | `/api/layouts/approvals` | Signed-in users; rows are scoped to layouts the caller can see. Optional `?status=` |
| `GET` | `/api/layouts/approvals/{id}` | Same visibility. Includes snapshot, published revision, and a cheap diff |
| `POST` | `/api/layouts/approvals/{id}/approve` | Admin or in-scope layout-manager |
| `POST` | `/api/layouts/approvals/{id}/reject` | Same; comment required |
| `POST` | `/api/layouts/approvals/{id}/withdraw` | Submitter |
| `GET`/`PUT` | `/api/layouts/approval-settings` | Admin |

`GET /api/me` includes `submit_layout_approval` and `approve_layouts`.

Submit, approve, reject, withdraw, and settings changes write `audit_events`.
