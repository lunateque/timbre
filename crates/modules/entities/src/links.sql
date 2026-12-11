-- Ownership upgrade: provider-declared archivability, recording MBID as a
-- strong key, reversible aliases and manual link overrides that survive
-- rescans. Existing rows keep their meaning: not archivable, no alias.
ALTER TABLE entities_item ADD COLUMN archivable INTEGER NOT NULL DEFAULT 0;
ALTER TABLE entities_item ADD COLUMN mbid TEXT;
ALTER TABLE entities_item ADD COLUMN alias_to TEXT;

UPDATE entities_item
   SET mbid = lower(trim(json_extract(meta_json, '$.mbid')))
 WHERE meta_json IS NOT NULL
   AND json_valid(meta_json)
   AND json_type(meta_json, '$.mbid') = 'text';

CREATE INDEX entities_item_alias_idx
    ON entities_item (user, alias_to) WHERE alias_to IS NOT NULL;

CREATE INDEX entities_source_link_source_idx
    ON entities_source_link (source, native);

-- state: 1 = pinned (manual link), 2 = rejected (never auto-link again).
CREATE TABLE entities_link_override (
    user TEXT NOT NULL,
    canonical_id TEXT NOT NULL,
    source TEXT NOT NULL,
    native TEXT NOT NULL,
    state INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (user, canonical_id, source, native)
) STRICT;
