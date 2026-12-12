<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/header-dark.svg">
  <img alt="Timbre is your own music server." src="docs/readme/header-light.svg" width="100%">
</picture>

Point Timbre at the music on your computer or NAS and listen through the apps you already use: anything that speaks
[OpenSubsonic](https://opensubsonic.netlify.app), or Timbre's own JSON API. Every feature is a module you can pull out,
and the server keeps running without it.

> **Phase 3 in progress.** Phase 1 (library, folders, device keys, activity, playlists, pure-Rust transcoding,
> OpenSubsonic with removable legacy XML/MD5 support, post-quantum HTTPS and `timbre init`) is complete. Phase 3 adds
> out-of-process source plugins, rich metadata, the ownership upgrade from remote tracks to local files, internet
> radio and an OpenSubsonic bridge for remote tracks. Interfaces may still change.

## Modules

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/bank-dark.svg">
  <img alt="Timbre's modules as a bank of keys; lit keys are built." src="docs/readme/bank-light.svg" width="100%">
</picture>

Each module is a crate that registers with the kernel and talks to the others only through signals and ports the
kernel defines. Removing one is a single command, and CI builds the server with each module left out.

```sh
cargo xtask module new radio      # creates crates/modules/radio and connects it
cargo xtask module remove radio   # takes it out again
```

| Module | What it does |
| :--- | :--- |
| `library` | Scans music roots, reads tags (including ISRC and MusicBrainz ids), search and browsing |
| `folders` | Folder browsing over the scanned roots |
| `stream` | Byte-range streaming, on-the-fly Opus/MP3/AAC transcoding, playback decisions |
| `auth` | Users and per-device keys |
| `auth_guard` | Login throttling per address and per user |
| `audit` | The security journal |
| `activity` | Stars, ratings, play counts, now playing, saved play queues and bookmarks |
| `playlists` | Playlists mixing local and remote tracks |
| `api` | The native `/api/v1` JSON API |
| `subsonic` | The OpenSubsonic API, including the bridge for remote tracks |
| `subsonic_legacy` | Legacy XML responses and password/MD5-token logins |
| `providers` | Supervises source plugins, their encrypted account vault and remote artwork |
| `entities` | Remote tracks a user keeps, delta sync, and links from remote tracks to local files |
| `mirror` | Opt-in mirror of each linked account's liked tracks and saved playlists |
| `radio` | Internet radio stations with one shared upstream per station |
| `hello` | A minimal example module |

## What runs today

```sh
cargo build --release
./target/release/timbre init --music /srv/music --admin admin --device phone
./target/release/timbre --config timbre.toml scan
./target/release/timbre --config timbre.toml library explain <file>
./target/release/timbre --config timbre.toml audit --since 2026-11-01
./target/release/timbre --config timbre.toml serve
```

`timbre init` writes a starter `timbre.toml` (with `self-signed`, `acme`, `manual` or `none` TLS), prepares an
owner-only data directory, and optionally creates the first admin user and device key. Built-in HTTPS runs TLS 1.3
with hybrid post-quantum key exchange (`X25519MLKEM768`) preferred by default, automatic Let's Encrypt issuance
(`tls-alpn-01` or `http-01`), and hot-reloading PEM files; a hardened systemd unit lives at
[docs/timbre.service](docs/timbre.service).

Device keys are stored only as SHA-256 digests by `auth`. Legacy Subsonic password and MD5-token clients are served by
the removable `subsonic_legacy` module (encrypted at rest with a local key file); remove it to run an API-key-only JSON
server. A device key can carry a stream profile for clients that never ask for a bitrate or format
(`timbre device update <id> --max-bitrate 96 --format opus`), over the `[subsonic]` `default_max_bitrate` and
`default_format`. Failed logins are throttled per address and per user, and every refused login, denied request and
user or key change lands in the journal for a year.

A minimal `timbre.toml`:

```toml
[library]
roots = ["/srv/music"]

[tls]
enabled = true
mode = "acme"
domains = ["music.example.com"]
contact = "you@example.com"
```

### Source plugins

A source is a separate program that speaks the framed `timbre-provider-v1` protocol over stdio, so a broken or
outdated source never takes the server down and is updated without rebuilding `timbre`. The SDK, a fixture plugin
and the `timbre-plugin-conformance` checker live in [plugin-sdk](plugin-sdk). Each plugin is pinned by its SHA-256:

```toml
[providers.plugins.example]
binary = "/opt/timbre/plugins/provider-example"
sha256 = "<sha-256 of the binary>"
```

Plugins advertise what they can do (search, collections, lyrics, album, artist and related pages, stations, library
writes); the server only offers what a plugin declares and answers `501` otherwise. Items carry release dates,
credits with roles, genres, loudness, preview and format details. Remote tracks a user stars, queues or adds to a
playlist are kept with their last known metadata, so a source going away never empties a playlist.

When a local file with the same ISRC or MusicBrainz recording id is scanned, it takes over playback of the remote
track under the same id: playlists, stars and history stay as they were. Links can be pinned, rejected or reset per
track and survive rescans. `POST /api/v1/entities/{id}/archive` copies a track into the library only when its source
marks it as archivable and an import directory is configured; everything else is refused.

When a remote track's own source refuses it before any audio is sent, the server plays the same recording from the
library or another ready source under the original id, matched by ISRC or by a strict title, artist and duration
match; `[providers] fallback_enabled` and `fallback_order` control it. A source account that needs linking again
answers `409`, never `401`, so clients keep their Timbre session. Admins with `providers.manage` set a plugin's
declared settings and turn it on or off through `/api/v1/providers/{id}/config` and `/enabled`; each change restarts
only that plugin.

### Internet radio

Admins add stations over `/api/v1/radio/stations` or the OpenSubsonic radio endpoints. Every listener of a station
shares one upstream connection; in-band ICY metadata is stripped byte-exactly and the current title is served as
now-playing. PLS and M3U station links are resolved through the same SSRF-guarded fetcher the plugins use.

### OpenSubsonic bridge

With `[subsonic] federated = true`, OpenSubsonic apps see and play kept remote tracks, their artwork and lyrics. With
`live_search = true`, a non-empty `search3` also searches linked sources within 1.5 seconds and returns what arrived
in time, while empty searches and full library listings stay local. The optional `[mirror]` module keeps each linked
account's liked tracks and saved playlists in the library for apps that only search their own offline copy. All three
are off by default.

On a 36,034-track library a first scan takes 62 seconds with the files already in the OS cache (6.5 minutes cold
from a hard disk), a rescan with no changes 0.6 seconds, and the idle server holds about 15 MB.

## Building

Rust 1.100 (pinned in `rust-toolchain.toml`) and a C compiler for the bundled SQLite and default TLS fallback. `just ci` runs every check CI
runs. Contributors and coding agents start at [AGENTS.md](AGENTS.md).

## License

[AGPL-3.0](LICENSE). Questions or ideas: me@lunateque.com.
