-- Global "Show Emergency page" setting. Written only when the key is absent.
-- Fresh installs (no users and no emergency configuration) default off.
-- The first upgrade that introduces this setting defaults on so the page
-- stays visible. An existing value is never overwritten.

INSERT INTO server_runtime_state (key, value_json, updated_at)
SELECT
    'show_emergency_page',
    CASE
        WHEN EXISTS (SELECT 1 FROM users)
          OR EXISTS (SELECT 1 FROM emergency_alerts)
          OR EXISTS (SELECT 1 FROM emergency_webhooks)
          OR EXISTS (SELECT 1 FROM emergency_cap_feeds)
        THEN '{"enabled":true}'
        ELSE '{"enabled":false}'
    END,
    to_char(timezone('UTC', now()), 'YYYY-MM-DD"T"HH24:MI:SS"Z"')
WHERE NOT EXISTS (
    SELECT 1 FROM server_runtime_state WHERE key = 'show_emergency_page'
);
