-- Extended provider metadata (release date, credits roles, genres, loudness,
-- formats, preview state, ...) as one JSON object; NULL when nothing is known.
ALTER TABLE entities_item ADD COLUMN meta_json TEXT;
