-- Optional site and building tags for registered clients. A future cluster
-- add-on can use these for site-aware routing without changing core tables
-- again. Existing rows stay untagged (NULL).

ALTER TABLE clients ADD COLUMN IF NOT EXISTS site text;
ALTER TABLE clients ADD COLUMN IF NOT EXISTS building text;
CREATE INDEX IF NOT EXISTS idx_clients_site ON clients(site);
