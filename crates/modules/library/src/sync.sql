ALTER TABLE library_state ADD COLUMN sync_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE library_state ADD COLUMN tombstone_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE library_state ADD COLUMN pruned_through_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE library_artists ADD COLUMN change_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE library_albums ADD COLUMN change_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE library_tracks ADD COLUMN change_seq INTEGER NOT NULL DEFAULT 0;

UPDATE library_artists
  SET change_seq = ranked.rn
  FROM (SELECT id, row_number() OVER (ORDER BY id) AS rn FROM library_artists) AS ranked
  WHERE library_artists.id = ranked.id;

UPDATE library_state
  SET sync_seq = max(sync_seq, coalesce((SELECT max(change_seq) FROM library_artists), 0))
  WHERE id = 1;

UPDATE library_albums
  SET change_seq = (SELECT sync_seq FROM library_state WHERE id = 1) + ranked.rn
  FROM (SELECT id, row_number() OVER (ORDER BY id) AS rn FROM library_albums) AS ranked
  WHERE library_albums.id = ranked.id;

UPDATE library_state
  SET sync_seq = max(sync_seq, coalesce((SELECT max(change_seq) FROM library_albums), 0))
  WHERE id = 1;

UPDATE library_tracks
  SET change_seq = (SELECT sync_seq FROM library_state WHERE id = 1) + ranked.rn
  FROM (
    SELECT id, row_number() OVER (ORDER BY id) AS rn
    FROM library_tracks
    WHERE album_id IS NOT NULL
  ) AS ranked
  WHERE library_tracks.id = ranked.id;

UPDATE library_state
  SET sync_seq = max(sync_seq, coalesce((SELECT max(change_seq) FROM library_tracks), 0))
  WHERE id = 1;

CREATE INDEX library_artists_change_seq ON library_artists(change_seq, id);
CREATE INDEX library_albums_change_seq ON library_albums(change_seq, id);
CREATE INDEX library_tracks_change_seq ON library_tracks(change_seq, id);

CREATE TABLE library_tombstones (
  seq INTEGER PRIMARY KEY,
  kind TEXT NOT NULL CHECK(kind IN ('artist', 'album', 'track')),
  entity_id TEXT NOT NULL
) STRICT;
CREATE INDEX library_tombstones_entity ON library_tombstones(kind, entity_id);
