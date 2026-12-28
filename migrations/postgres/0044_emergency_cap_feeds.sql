-- CAP 1.2 / NWS weather alert feeds (Phase 4 F14).
-- Emergency alerting stays in core. Feeds poll NWS or a generic CAP URL and
-- create alerts through the shared emergency_alerts path (source=cap).
-- Area mappings resolve to all / clients / site / building at trigger time.

CREATE TABLE IF NOT EXISTS emergency_cap_feeds (
    id text PRIMARY KEY,
    name text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('nws', 'cap_url')),
    url text,
    nws_zones text,
    nws_counties text,
    nws_same text,
    nws_fips text,
    nws_area text,
    nws_point text,
    enabled boolean NOT NULL DEFAULT true,
    poll_interval_seconds integer NOT NULL DEFAULT 60,
    min_severity text NOT NULL DEFAULT 'Minor',
    allowed_event_types text,
    event_template_mapping text,
    default_priority integer NOT NULL DEFAULT 70,
    auto_clear boolean NOT NULL DEFAULT true,
    allow_test boolean NOT NULL DEFAULT false,
    created_by text,
    created_at text NOT NULL,
    last_polled_at text,
    last_status text,
    last_error text,
    etag text,
    last_modified text,
    consecutive_failures integer NOT NULL DEFAULT 0,
    backoff_until text
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_emergency_cap_feeds_name
    ON emergency_cap_feeds (name);

CREATE TABLE IF NOT EXISTS emergency_cap_area_mappings (
    id text PRIMARY KEY,
    feed_id text NOT NULL REFERENCES emergency_cap_feeds(id) ON DELETE CASCADE,
    area_type text NOT NULL CHECK (area_type IN ('ugc_zone', 'ugc_county', 'same', 'fips', 'polygon', 'any')),
    area_value text,
    target_scope text NOT NULL CHECK (target_scope IN ('all', 'clients', 'site', 'building')),
    target_value text
);

CREATE INDEX IF NOT EXISTS idx_emergency_cap_area_mappings_feed
    ON emergency_cap_area_mappings (feed_id);

ALTER TABLE emergency_alerts ADD COLUMN IF NOT EXISTS cap_feed_id text;

CREATE UNIQUE INDEX IF NOT EXISTS idx_emergency_alerts_cap_external
    ON emergency_alerts (cap_feed_id, external_id)
    WHERE cap_feed_id IS NOT NULL AND external_id IS NOT NULL;
