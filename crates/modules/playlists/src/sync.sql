CREATE TABLE playlists_sync (
  id INTEGER PRIMARY KEY CHECK(id = 1),
  seq INTEGER NOT NULL DEFAULT 0,
  shared_tombstone_count INTEGER NOT NULL DEFAULT 0,
  pruned_through_seq INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO playlists_sync(id, seq, shared_tombstone_count, pruned_through_seq) VALUES(1, 0, 0, 0);

CREATE TABLE playlists_owner_sync (
  owner TEXT PRIMARY KEY,
  tombstone_count INTEGER NOT NULL DEFAULT 0,
  pruned_through_seq INTEGER NOT NULL DEFAULT 0
) STRICT;

ALTER TABLE playlists_lists ADD COLUMN change_seq INTEGER NOT NULL DEFAULT 0;

UPDATE playlists_lists
  SET change_seq = ranked.rn
  FROM (
    SELECT id, row_number() OVER (ORDER BY created_at, id) AS rn
    FROM playlists_lists
  ) AS ranked
  WHERE playlists_lists.id = ranked.id;

UPDATE playlists_sync
  SET seq = max(seq, coalesce((SELECT max(change_seq) FROM playlists_lists), 0))
  WHERE id = 1;

CREATE INDEX playlists_lists_owner_seq ON playlists_lists(owner, change_seq, id);
CREATE INDEX playlists_lists_public_seq ON playlists_lists(public, change_seq, id);

CREATE TABLE playlists_tombstones (
  seq INTEGER PRIMARY KEY,
  playlist_id TEXT NOT NULL,
  owner TEXT NOT NULL,
  audience TEXT NOT NULL CHECK(audience IN ('owner', 'others', 'all'))
) STRICT;
CREATE INDEX playlists_tombstones_playlist ON playlists_tombstones(playlist_id);
CREATE INDEX playlists_tombstones_audience_seq ON playlists_tombstones(audience, seq);
CREATE INDEX playlists_tombstones_owner_audience_seq ON playlists_tombstones(owner, audience, seq);
