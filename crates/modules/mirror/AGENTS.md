# crates/modules/mirror

## Purpose

Bounded mirror of linked provider libraries for clients that only sync the
local library (offline-first OpenSubsonic players read `getStarred2` and
`getPlaylists`, never a provider). For each opted-in user and each linked,
healthy provider account a pass:

- reads the account's liked tracks (`CollectionKind::LikedTracks`, only when
  the plugin advertises `typed_collections`), stores them in `Entities` with
  `Retention::Durable` and stars them in `Activity`. A track the user had
  starred before is left alone; a mirrored star whose track is no longer
  liked upstream is removed again;
- reads the saved playlists (`CollectionKind::Playlists`), stores their
  tracks durably and writes each as a private playlist of the user named
  after the remote one, replacing its tracks on every pass (recreated when
  the user deleted it; removed when the remote playlist is gone).

`mirror_stars` and `mirror_playlists` record what the mirror created, so a
pass changes nothing the user made. Unlinking an account
(`ProviderUnlinked`) removes its mirrored stars and playlists; removing a
user (`UserRemoved`) drops the user's rows.

Guards against bursts and rate limits: passes run one after another on the
single `mirror.run` job, so at most one provider library is read at a time
on the whole server and never on a request path. A pair is due when first
seen, then every `interval_minutes` plus a stable per-pair spread of up to a
tenth of the interval; a failed pass retries after 1 minute, doubling up to
the interval. Every collection read stops at its cap.

```toml
[mirror]
enabled = false          # nothing runs unless true
# users = ["alice"]      # absent: every user with a linked account
max_tracks = 2000        # 1..=10000 liked tracks per provider account
max_playlists = 50       # 0..=500 playlists per provider account
max_playlist_tracks = 500  # 1..=5000 tracks per mirrored playlist
interval_minutes = 360   # 15..=10080 between passes of one account
poll_secs = 30           # 1..=3600 between looks for due accounts
```

Mirrored items are remote `<provider>~<native>` ids: OpenSubsonic shows them
with `[subsonic].federated = true`, the native API to clients that send
`X-Timbre-Capabilities: entities=1`.

## Ports

- Provides none.
- Reads (optional): `Providers`, `Entities`, `Activity`, `Playlists`,
  `Directory`. Without `Providers` no pass runs; without `Entities` a pass
  fails with `mirror.unavailable`; without `Activity` or `Playlists` that half
  is skipped.
- Uses `timbre_edge_sqlite::SharedDatabase` and `timbre_edge_config::Config`.

## Signals

- Subscribes: `ProviderUnlinked`, `UserRemoved`.

## Log events

`mirror.run` (job), `mirror.started`, `mirror.round_failed`,
`mirror.pass_started`, `mirror.pass_finished` (`liked`, `starred`,
`unstarred`, `playlists`, `playlists_removed`, `elapsed_ms`),
`mirror.pass_failed` (`code`, `failures`, `retry_secs`),
`mirror.unlinked_cleared`, `mirror.unlinked_clear_failed`.

## Failures

- `mirror.not_configured` (503): used before configuration ran or without a
  database.
- `mirror.invalid_config` (500): a `[mirror]` setting is out of range.
- `mirror.unavailable` (503): `Providers` or `Entities` is not registered.
