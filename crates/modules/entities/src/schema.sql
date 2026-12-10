CREATE TABLE entities_user_seq (
    user TEXT PRIMARY KEY,
    seq INTEGER NOT NULL,
    pruned_through_seq INTEGER NOT NULL
) STRICT;

CREATE TABLE entities_item (
    user TEXT NOT NULL,
    canonical_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    kind INTEGER NOT NULL,
    native TEXT NOT NULL,
    delivery INTEGER NOT NULL,
    retention INTEGER NOT NULL,
    retain_until_ms INTEGER,
    touched_at_ms INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    rev INTEGER NOT NULL,
    title TEXT NOT NULL,
    artists_json TEXT NOT NULL,
    album_ref TEXT,
    album_name TEXT,
    duration_ms INTEGER,
    isrc TEXT,
    art_id TEXT,
    explicit INTEGER,
    track_number INTEGER,
    disc_number INTEGER,
    year INTEGER,
    region TEXT,
    playable_formats_json TEXT NOT NULL,
    provider_liked INTEGER,
    first_missing_at_ms INTEGER,
    unavailable_code INTEGER,
    PRIMARY KEY (user, canonical_id)
) STRICT;

CREATE INDEX entities_item_sync_idx
    ON entities_item (user, seq, canonical_id);

CREATE INDEX entities_item_provider_idx
    ON entities_item (user, provider);

CREATE INDEX entities_item_transient_idx
    ON entities_item (user, retention, touched_at_ms);

CREATE TABLE entities_source_link (
    user TEXT NOT NULL,
    canonical_id TEXT NOT NULL,
    source TEXT NOT NULL,
    native TEXT NOT NULL,
    delivery INTEGER NOT NULL,
    origin INTEGER NOT NULL,
    confidence INTEGER NOT NULL,
    quality_hint TEXT,
    PRIMARY KEY (user, canonical_id, source, native)
) STRICT;

CREATE TABLE entities_tombstone (
    user TEXT NOT NULL,
    seq INTEGER NOT NULL,
    canonical_id TEXT NOT NULL,
    PRIMARY KEY (user, seq)
) STRICT;

CREATE INDEX entities_tombstone_id_idx
    ON entities_tombstone (user, canonical_id);
