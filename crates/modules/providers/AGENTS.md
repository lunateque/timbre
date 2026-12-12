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
  advertised capability), `ProviderSetup` (operator settings and on/off
  switches)

## Setup

A plugin declares `config_fields` and `auth_hints` in its `HELLO`. Operators
with `providers.manage` store values through `ProviderSetup::configure`:
every value is sealed in `providers_secret` with the vault key under the
`admin` AAD kind bound to `(provider, key, version)` and only ever leaves
the process as the plugin's environment. Stored values win over
`[providers.plugins.<id>.env]`; keys outside `TIMBRE_[A-Z0-9_]+` or equal
to `TIMBRE_PROXY_URL` are refused and never passed. `providers_plugin_state`
keeps the on/off switch, which wins over `enabled` in `timbre.toml`.
Every change restarts only that plugin (`SupervisorPool::restart`, guarded
by a per-slot generation so a slower earlier spawn is discarded) and drops
its cached locators. The setup view never carries a secret value; values of
non-secret settings are shown to managers only.

## Permissions

- `providers.manage`: read the setup of one plugin, change its settings,
  turn it on or off.

## Signals

- Publishes: `ProviderUnlinked` (strictly after vault commit)
- Subscribes: `UserRemoved`

## Failures

`providers.not_configured`, `providers.invalid_config`,
`providers.unknown_provider`, `providers.unavailable`,
`providers.relink_required`, `providers.vault_unavailable`,
`providers.vault_io`, `providers.not_found`, `providers.not_supported`,
`providers.busy`, `providers.bad_request`, `providers.forbidden` (403,
missing `providers.manage`), `providers.art_fetch_failed`,
`providers.internal`.
