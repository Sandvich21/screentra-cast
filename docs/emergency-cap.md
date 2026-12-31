# Weather / CAP feeds

CAP 1.2 and NWS weather alerts stay in core with manual and webhook
emergency alerts. Administrators configure feeds on **Emergency → Weather /
CAP feeds**. Operators and viewers can read feed status. The Emergency page
can be hidden under **System → Settings** without stopping the poller; see
`docs/settings.md`.

## NWS zones

An NWS feed queries `https://api.weather.gov/alerts/active`. Provide at
least one of:

- forecast zones such as `OKZ025`
- county UGC codes such as `OKC109` (Oklahoma County)
- a two-letter state/area (`OK`)
- a point (`35.47,-97.52`)

SAME and FIPS codes (`040109`) are used by area mappings. A generic CAP
feed takes an HTTP(S) URL that returns CAP XML, CAP ATOM, or NWS GeoJSON.

## User-Agent

NWS requires a descriptive User-Agent with contact information. Set
`SCREENTRA_NWS_USER_AGENT`, for example:

```text
ScreentraCast/0.1.22 (ops@example.com)
```

The default value uses `contact=admin@localhost` and should be replaced
before production polling.

## Mappings

Each feed has area mappings from UGC zone/county, SAME, FIPS, polygon, or
any area to `all`, selected clients, a site tag, or a building tag. Site
and building tags resolve to client ids when the alert is created, and the
stored alert keeps the existing `clients` target shape.

`min_severity` drops weaker CAP severities. Event-to-template mapping
chooses the overlay, for example Tornado Warning → Shelter in Place.
Unmapped events default to Severe Weather, or Shelter in Place / Evacuation
when the event name says so.

Only `Actual` alerts are ingested unless the feed allows Test/Exercise.
The CAP identifier is stored as `external_id` for idempotency. An Update
replaces the referenced alert and bumps `version` so players redisplay.
Cancel or expiry clears the alert when auto-clear is on.

**Test fetch** downloads and parses the feed, shows matched alerts and
targets, and creates nothing.

## High availability

The poller takes the Postgres advisory lock
`screentra.job.emergency_cap_poller`. Exactly one node polls. Other nodes
skip until the lock is free. Status shows last poll, last error, and the
lock holder. Conditional GET uses ETag / Last-Modified. Fetch errors back
off exponentially and never stop the server.
