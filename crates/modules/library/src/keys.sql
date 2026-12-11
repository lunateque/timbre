-- Strong recording keys (ISRC, MusicBrainz recording id) per track, kept
-- normalized so other modules can find a local file by key without parsing
-- every tag snapshot.
CREATE TABLE library_track_keys (
  track_id INTEGER NOT NULL REFERENCES library_tracks ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK(kind IN ('isrc','mbid')),
  value TEXT NOT NULL,
  PRIMARY KEY(track_id, kind, value)
) STRICT;
CREATE INDEX library_track_keys_value ON library_track_keys(kind, value, track_id);

INSERT OR IGNORE INTO library_track_keys(track_id, kind, value)
  SELECT t.id, 'isrc', upper(replace(replace(trim(j.value), '-', ''), ' ', ''))
  FROM library_tracks t, json_each(t.source, '$.fields.isrc') j
  WHERE j.type = 'text' AND trim(j.value) != '';

INSERT OR IGNORE INTO library_track_keys(track_id, kind, value)
  SELECT id, 'mbid', lower(trim(recording_id))
  FROM library_tracks
  WHERE recording_id IS NOT NULL AND trim(recording_id) != '';
