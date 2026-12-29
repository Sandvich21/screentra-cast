-- Host-wide runtime flags that must survive a restart and be covered by
-- pg_dump. The first key is read-only maintenance. Later phases can store
-- write-state and fencing metadata in the same table.

CREATE TABLE IF NOT EXISTS server_runtime_state (
    key text PRIMARY KEY,
    value_json text NOT NULL,
    updated_at text NOT NULL
);
