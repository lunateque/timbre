# crates/modules/entities

## Purpose

Durable per-user canonical remote entity store and delta sync domain. Stores
materialized remote track/album/artist/playlist snapshots and origin source
links in SQLite (`entities_*`), resolves stored remote ids synchronously
without calling `Catalog`, computes runtime delivery dynamically from
`Providers::account_view`, tracks two-strike upstream availability, purges
snapshots on `ProviderUnlinked` and `UserRemoved`, and sweeps unreferenced
transient items with a 24-hour grace window and per-user transient cap.

Ownership upgrade: local catalog tracks link onto canonical remote tracks
without changing the canonical id, so playlists, stars, history and queues
keep it. A strong key (ISRC or recording MBID, normalized) that names exactly
one local track and exactly one of the user's entities becomes an automatic
`isrc` / `mbid` link; several local tracks or several of the user's entities
under one key only produce `suggested` links, which never play. Automatic
links are recomputed from scratch on every `CatalogIndexed` and after every
materialization (the reverse direction), so a changed tag or a deleted file
takes its link away. Manual overrides live in `entities_link_override`: a pin
(`user` link) and a rejection both survive rescans; a reset forgets the
decision and re-runs matching. `local_source` picks a pinned link first.
Aliases (`entities_item.alias_to`) merge per user: the alias row resolves to
the surviving entity, its links join the survivor's sources, delta sync emits
an `Alias` redirect, and `remove_alias` splits them again.

`archive` materializes the item durably, then refuses (`403
entities.archive_forbidden`) unless the snapshot is `archivable`, not a
preview, and its origin link delivers `Bytes`; with no library import
directory it answers `409 entities.archive_disabled`. Otherwise it reads the
full original through `Providers::open`, writes
`<import_dir>/<provider>/<native>.<ext>` via a `.part` file, asks the catalog
to index it, and pins the new local track. An identical earlier file is
reused without downloading.

Migrations: `1` schema, `2` `meta_json`, `3` (`links.sql`) adds `archivable`,
`mbid`, `alias_to` and `entities_link_override`; existing rows read as not
archivable and not aliased.

## Ports

- Provides: `Entities`
- Reads (optional): `Providers`, `Activity`, `Playlists`, `Catalog`

## Signals

- Subscribes: `ProviderUnlinked`, `UserRemoved`, `CatalogIndexed`

## Log events

`entities.sweep`, `entities.sweep_completed`, `entities.provider_purged`,
`entities.user_purged`, `entities.links_reconciled` (`linked`, `suggested`,
`unlinked`, `entities`), `entities.link_reconcile_failed`,
`entities.link_overridden` (`action` = `pin` | `reject` | `reset`),
`entities.source_linked`, `entities.alias_changed`, `entities.archived`,
`entities.archive_refused`.

## Failures

`entities.not_configured`, `entities.invalid_config`, `entities.invalid_input`,
`entities.not_found`, `entities.not_supported`, `entities.providers_unavailable`,
`entities.catalog_unavailable` (`503`), `entities.archive_forbidden` (`403`),
`entities.archive_disabled` (`409`), `entities.archive_failed` (`502`),
`entities.internal`.
