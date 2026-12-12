CREATE TABLE providers_plugin_state (
    provider TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
