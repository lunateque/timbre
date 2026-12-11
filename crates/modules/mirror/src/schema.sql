CREATE TABLE mirror_playlists (
  owner TEXT NOT NULL,
  provider TEXT NOT NULL,
  remote TEXT NOT NULL,
  playlist_id TEXT NOT NULL,
  PRIMARY KEY (owner, remote)
) STRICT;

CREATE INDEX mirror_playlists_provider ON mirror_playlists(owner, provider);

CREATE TABLE mirror_stars (
  owner TEXT NOT NULL,
  provider TEXT NOT NULL,
  track TEXT NOT NULL,
  PRIMARY KEY (owner, track)
) STRICT;

CREATE INDEX mirror_stars_provider ON mirror_stars(owner, provider);
