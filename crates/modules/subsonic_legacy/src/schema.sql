CREATE TABLE subsonic_legacy_secrets (
  device_id TEXT PRIMARY KEY,
  user_name TEXT NOT NULL,
  key_prefix TEXT NOT NULL,
  issued_at INTEGER NOT NULL,
  ciphertext BLOB NOT NULL
) STRICT;

CREATE INDEX subsonic_legacy_secrets_user
  ON subsonic_legacy_secrets(user_name, issued_at DESC, device_id);
