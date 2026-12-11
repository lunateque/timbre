# crates/modules/providers

## Purpose

External music provider coordinator: supervises out-of-process
`timbre-provider-v1` plugins, stores per-user encrypted credentials in the
SQLite vault (`providers_account`, `providers_secret`) with atomic `0o600`
`providers.key` and length-prefixed AAD, maintains synchronous memory-only
`AccountView` and per-user weighed snapshot LRU caches, serves remote audio
(`Bytes`, `Timed`, `ClientDrm`) with per-`(user, provider)` read permits, and
caches server-hashed remote artwork (`pa~<32-hex>`, salted per user for
account-scoped items) in a 512 MiB disk LRU.

## Ports

- Provides: `Providers`, `RemoteArtwork`, `ProviderDiscovery` (lyrics, album,
  artist, related, station and library writes, each gated by the plugin's
  advertised capability)

## Signals

- Publishes: `ProviderUnlinked` (strictly after vault commit)
- Subscribes: `UserRemoved`

## Failures

`providers.not_configured`, `providers.invalid_config`,
`providers.unknown_provider`, `providers.unavailable`,
`providers.relink_required`, `providers.vault_unavailable`,
`providers.vault_io`, `providers.not_found`, `providers.not_supported`,
`providers.busy`, `providers.bad_request`, `providers.art_fetch_failed`,
`providers.internal`.
