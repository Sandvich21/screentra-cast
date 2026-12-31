# Settings

Global dashboard settings live on **System**. Administrators change them;
other signed-in roles can read the current values.

## Show Emergency page

**Show Emergency page** controls whether the core Emergency nav item and page
appear in the web UI.

- Fresh installs default **off**. First-run setup offers the same checkbox,
  also off unless the administrator turns it on.
- The first upgrade that introduces the setting defaults **on**, so an
  existing Emergency page does not disappear unexpectedly.
- The value is stored in `server_runtime_state` under `show_emergency_page`
  (migration `0047_show_emergency_page`).
- After the setting has a value, updates never change it. A later migration,
  release, restart, re-seed, settings reload, or installer step writes the
  default only when the key is absent. An administrator's on or off choice
  stays until they change it again.

`GET /api/settings` returns the toggle plus warning fields
(`configured_cap_feeds`, `configured_webhooks`, `active_alert`,
`hide_warning`). `PUT /api/settings` is administrator-only.
`GET /api/setup/status` and `POST /api/setup` expose the same toggle for
first-run. `GET /api/me` includes `show_emergency_page`.

When the page is off:

- The Emergency nav item is hidden for every role.
- A direct `#emergency` or `?page=emergency` URL shows **disabled in
  Settings** for administrators and **Not found** for other roles.
- Dashboard links to the Emergency page are hidden. An active emergency
  alert still shows the dashboard banner, and players still paint the
  overlay.
- Emergency HTTP APIs keep the same permission checks as before.

Hiding the page does not stop configured CAP/NWS feeds, webhooks, or an
active alert. If any of those are present, Settings shows a warning before
an administrator turns the page off.

See also `docs/emergency-webhooks.md` and `docs/emergency-cap.md`.
