# crates/modules/entities

## Purpose

Durable per-user canonical remote entity store and delta sync domain. Stores
materialized remote track/album/artist/playlist snapshots and origin source
links in SQLite (`entities_*`), resolves stored remote ids synchronously
without calling `Catalog`, computes runtime delivery dynamically from
`Providers::account_view`, tracks two-strike upstream availability, purges
snapshots on `ProviderUnlinked` and `UserRemoved`, and sweeps unreferenced
transient items with a 24-hour grace window and per-user transient cap.

## Ports

- Provides: `Entities`
- Reads (optional): `Providers`, `Activity`, `Playlists`

## Signals

- Subscribes: `ProviderUnlinked`, `UserRemoved`

## Failures

`entities.not_configured`, `entities.invalid_config`, `entities.invalid_input`,
`entities.not_found`, `entities.not_supported`, `entities.providers_unavailable`,
`entities.internal`.
