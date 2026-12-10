CREATE TABLE providers_account (
    user TEXT NOT NULL,
    provider TEXT NOT NULL,
    account_id TEXT NOT NULL,
    display TEXT,
    version INTEGER NOT NULL,
    credential_blob BLOB NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (user, provider),
    UNIQUE (provider, account_id)
) STRICT;

CREATE TABLE providers_secret (
    provider TEXT NOT NULL,
    key_name TEXT NOT NULL,
    version INTEGER NOT NULL,
    secret_blob BLOB NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (provider, key_name)
) STRICT;

CREATE TABLE providers_remote_art (
    hash TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    art_key TEXT NOT NULL,
    art_url TEXT,
    url_expires_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX providers_remote_art_provider_idx
    ON providers_remote_art (provider);

CREATE TABLE providers_art_cache (
    cache_key TEXT PRIMARY KEY,
    hash TEXT NOT NULL,
    size INTEGER NOT NULL,
    file_name TEXT NOT NULL,
    mime TEXT NOT NULL,
    etag TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    last_used_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX providers_art_cache_lru_idx
    ON providers_art_cache (last_used_ms ASC);
