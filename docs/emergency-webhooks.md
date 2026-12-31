# Emergency webhooks

External systems can trigger or clear emergency alerts with a signed POST.
Administrators create integrations on **Emergency → Webhooks**. The secret is
shown once, stored encrypted with `emergency-webhook.key`, and never returned
again. The Emergency page can be hidden under **System → Settings** without
disabling webhook delivery; see `docs/settings.md`.

## Endpoint

- `POST /api/emergency/webhook/{webhook_id}`
- `POST /api/emergency/webhook` with header `X-Screentra-Webhook-Id`

The body is limited to 64 KiB.

## Signing

Compute HMAC-SHA256 over:

```text
timestamp + "." + nonce + "." + raw_body
```

Send:

| Header | Value |
| --- | --- |
| `X-Screentra-Timestamp` | Unix seconds |
| `X-Screentra-Nonce` | 8–128 characters of `[A-Za-z0-9_-]` |
| `X-Screentra-Signature` | `sha256=<hex>` |

The server rejects timestamps more than 5 minutes off, reused nonces, disabled
integrations, unknown templates, and targets outside the integration scope.

## Body

```json
{
  "action": "trigger",
  "template": "lockdown",
  "title": "LOCKDOWN",
  "message": "Lockdown is in effect.",
  "severity": "critical",
  "targets": "all",
  "expires_in_seconds": 3600,
  "external_id": "panel-1"
}
```

`action` is `trigger` or `clear`. `targets` is `"all"` or an array of client
ids. The same `external_id` returns the existing alert instead of creating a
duplicate. Clear requires `alert_id` or `external_id`, and a webhook can clear
only alerts it created unless the integration allows clearing any.

Alerts created this way store `source=webhook` and `triggered_by` as the
webhook name.

## Example

```bash
TIMESTAMP=$(date +%s)
NONCE=$(openssl rand -hex 16)
BODY='{"action":"trigger","template":"lockdown","external_id":"panel-1"}'
SIG=$(printf '%s.%s.%s' "$TIMESTAMP" "$NONCE" "$BODY" | openssl dgst -sha256 -hmac "$SECRET" | awk '{print $2}')
curl -sS -X POST "$SERVER/api/emergency/webhook/$WEBHOOK_ID" \
  -H "Content-Type: application/json" \
  -H "X-Screentra-Timestamp: $TIMESTAMP" \
  -H "X-Screentra-Nonce: $NONCE" \
  -H "X-Screentra-Signature: sha256=$SIG" \
  --data "$BODY"
```

Keep `emergency-webhook.key` with the database. A restored database without
that file cannot decrypt stored webhook secrets; rotate the secret after
restore.
