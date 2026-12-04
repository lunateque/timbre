CREATE TABLE activity_sync (
  user TEXT PRIMARY KEY,
  seq INTEGER NOT NULL DEFAULT 0,
  tombstone_count INTEGER NOT NULL DEFAULT 0,
  pruned_through_seq INTEGER NOT NULL DEFAULT 0,
  scrobble_dedup_count INTEGER NOT NULL DEFAULT 0
) STRICT;

ALTER TABLE activity_stars ADD COLUMN change_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE activity_ratings ADD COLUMN change_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE activity_track_plays ADD COLUMN change_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE activity_bookmarks ADD COLUMN change_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE activity_play_queues ADD COLUMN change_seq INTEGER NOT NULL DEFAULT 0;

INSERT OR IGNORE INTO activity_sync(user, seq)
  SELECT user, 0 FROM activity_stars
  UNION SELECT user, 0 FROM activity_ratings
  UNION SELECT user, 0 FROM activity_track_plays
  UNION SELECT user, 0 FROM activity_bookmarks
  UNION SELECT user, 0 FROM activity_play_queues;

UPDATE activity_stars
  SET change_seq = ranked.rn
  FROM (
    SELECT user, kind, item_id,
           row_number() OVER (PARTITION BY user ORDER BY kind, item_id) AS rn
    FROM activity_stars
  ) AS ranked
  WHERE activity_stars.user = ranked.user
    AND activity_stars.kind = ranked.kind
    AND activity_stars.item_id = ranked.item_id;

UPDATE activity_sync
  SET seq = max(
    seq,
    coalesce((SELECT max(change_seq) FROM activity_stars WHERE activity_stars.user = activity_sync.user), 0)
  );

UPDATE activity_ratings
  SET change_seq = (SELECT seq FROM activity_sync WHERE activity_sync.user = ranked.user) + ranked.rn
  FROM (
    SELECT user, kind, item_id,
           row_number() OVER (PARTITION BY user ORDER BY kind, item_id) AS rn
    FROM activity_ratings
  ) AS ranked
  WHERE activity_ratings.user = ranked.user
    AND activity_ratings.kind = ranked.kind
    AND activity_ratings.item_id = ranked.item_id;

UPDATE activity_sync
  SET seq = max(
    seq,
    coalesce((SELECT max(change_seq) FROM activity_ratings WHERE activity_ratings.user = activity_sync.user), 0)
  );

UPDATE activity_track_plays
  SET change_seq = (SELECT seq FROM activity_sync WHERE activity_sync.user = ranked.user) + ranked.rn
  FROM (
    SELECT user, track_id,
           row_number() OVER (PARTITION BY user ORDER BY track_id) AS rn
    FROM activity_track_plays
  ) AS ranked
  WHERE activity_track_plays.user = ranked.user
    AND activity_track_plays.track_id = ranked.track_id;

UPDATE activity_sync
  SET seq = max(
    seq,
    coalesce((SELECT max(change_seq) FROM activity_track_plays WHERE activity_track_plays.user = activity_sync.user), 0)
  );

UPDATE activity_bookmarks
  SET change_seq = (SELECT seq FROM activity_sync WHERE activity_sync.user = ranked.user) + ranked.rn
  FROM (
    SELECT user, track_id,
           row_number() OVER (PARTITION BY user ORDER BY track_id) AS rn
    FROM activity_bookmarks
  ) AS ranked
  WHERE activity_bookmarks.user = ranked.user
    AND activity_bookmarks.track_id = ranked.track_id;

UPDATE activity_sync
  SET seq = max(
    seq,
    coalesce((SELECT max(change_seq) FROM activity_bookmarks WHERE activity_bookmarks.user = activity_sync.user), 0)
  );

UPDATE activity_play_queues
  SET change_seq = (SELECT seq FROM activity_sync WHERE activity_sync.user = activity_play_queues.user) + 1;

UPDATE activity_sync
  SET seq = max(
    seq,
    coalesce((SELECT max(change_seq) FROM activity_play_queues WHERE activity_play_queues.user = activity_sync.user), 0)
  );

CREATE INDEX activity_stars_change_seq ON activity_stars(user, change_seq);
CREATE INDEX activity_ratings_change_seq ON activity_ratings(user, change_seq);
CREATE INDEX activity_track_plays_change_seq ON activity_track_plays(user, change_seq);
CREATE INDEX activity_bookmarks_change_seq ON activity_bookmarks(user, change_seq);
CREATE INDEX activity_play_queues_change_seq ON activity_play_queues(user, change_seq);

CREATE TABLE activity_tombstones (
  user TEXT NOT NULL,
  seq INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN (
    'star_track', 'star_album', 'star_artist',
    'rating_track', 'rating_album', 'rating_artist',
    'bookmark', 'play_queue'
  )),
  entity_id TEXT NOT NULL,
  PRIMARY KEY (user, seq)
) STRICT, WITHOUT ROWID;
CREATE INDEX activity_tombstones_entity ON activity_tombstones(user, kind, entity_id);

CREATE TABLE activity_scrobble_dedup (
  user TEXT NOT NULL,
  op_id TEXT NOT NULL,
  recorded_at INTEGER NOT NULL,
  PRIMARY KEY (user, op_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX activity_scrobble_dedup_recorded
  ON activity_scrobble_dedup(user, recorded_at, op_id);
