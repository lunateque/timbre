# crates/modules/subsonic

## Purpose

Modern OpenSubsonic API adapter exposing Timbre's domain ports (`Catalog`,
`Artwork`, `Folders`, `Directory`, `Activity`, `Playlists`, `Media`, `Radio`) over
`/rest/<method>` and `/rest/<method>.view` (`GET`, `POST`, plus `HEAD` for
media endpoints). Owns no persistent data: every response is translated on
the fly from ports and rendered through `edge/subsonic` (JSON directly, or
XML via the optional `SubsonicXml` port when `subsonic_legacy` is present).

## Ports

Consumes `Catalog`, `Artwork`, `Folders`, `Directory`, `Activity`, `Playlists`,
`Media`, `Radio`, and optional `SubsonicXml`, `Entities`, `Providers`,
`ProviderDiscovery` and `RemoteArtwork` (remote tracks only). Tolerates any absent port per the
phase 1 tolerance table; without `Radio` the four internet radio endpoints
answer error `0` "not available on this server". `streamUrl` in
`getInternetRadioStations` is the station's own upstream URL, as the spec
expects clients to play it directly; creating, changing and deleting a
station needs `radio.manage` (error `50` otherwise).

## Config (`[subsonic]`)

- `share_now_playing`: default `false`; `true` shows every user's active playback in `getNowPlaying`
- `append_album_version`: default `false`; `true` appends ` (<version>)` to album titles
- `max_cover_art_size`: default `2048`, range `1..=8192`; a larger `getCoverArt` `size` is clamped to it
- `default_max_bitrate`: unset by default, range `6..=1411` kbps; stands in for `maxBitRate`
- `default_format`: unset by default, one of `opus`, `mp3`, `aac`, `raw`; stands in for `format`
- `federated`: default `false`; `true` runs `/rest` under `IdScope::Federated` (see Remote tracks)
- `live_search`: default `false`, needs `federated = true`; a non-empty `search3` also searches the caller's providers

`stream` takes `maxBitRate` and `format` each on its own: the client's
parameter, else the profile of the device whose key authenticated the request
(`timbre device issue|update --max-bitrate --format`, read through
`Directory::device`), else `default_max_bitrate` and `default_format`, else
none, which serves the original file. `maxBitRate=0` counts as absent, since
clients send it when their user set no limit. A format forces a transcode as
the client parameter does, and `raw` serves the original whatever the cap; a
cap alone transcodes only a source above it, to Opus. No decision looks at the
client name or user agent. `getCoverArt` evaluates `If-None-Match` through
`timbre-edge-byteserve`, enforces the cached-file size cap on both `GET` and
`HEAD`, resolves `pl-<id>` across up to 20 tracks, and sets
`Cache-Control: private, max-age=300, must-revalidate` for non-content-hashed
artwork ids (`pl-*`, `fd-*`, and entity ids).

## Remote tracks

Off by default, so `/rest` stays byte-for-byte local. With `federated = true`
a remote track is a song whose id is its unprefixed `<provider>~<native>`
wire id (local ids keep `tr-`). Stored remote entities (`Entities`) render in
`getStarred2`, `getPlaylist`, the play queue, bookmarks and `getNowPlaying`;
`getSong` reads the stored or provider-cached snapshot and never the network.
Album and artist links are omitted on remote songs. `star`, `savePlayQueue*`,
`createBookmark`, `createPlaylist` and `updatePlaylist` store remote tracks
durably (`Entities::materialize`) before writing. `stream` and `download`
play remote ids through `Media`; a transcode or `timeOffset` request falls
back to the provider's own delivery when no local file is linked (a `Timed`
delivery seeks and answers `X-Timbre-Start-Ms`; a byte delivery starts at 0).
`getCoverArt` serves `pa~<32-hex>` through `RemoteArtwork`.
`getLyricsBySongId` reads remote lyrics through `ProviderDiscovery` into the
same `structuredLyrics` shape as local ones.

`search3` with an empty or blank query (the full-library sync of offline
clients), `getArtists`, `getAlbumList2` and `getPlaylists` read local storage
only. With `live_search = true` a non-empty `search3` whose local song page
is not full continues it with remote songs: the song window runs over the
local matches followed by the remote ones (up to 100 deep), in provider id
order. Every linked, ready or degraded provider is searched as a detached
task; the request waits at most 1.5 s in total and keeps whatever arrived, so
a slow or failing provider only drops its own songs. Identical concurrent
searches of one user share a flight; a provider with 4 unfinished searches is
skipped until they end (or turn 60 s stale). Client-side DRM tracks are left
out. Optional ports: `Entities`, `Providers`, `ProviderDiscovery`,
`RemoteArtwork`; each absent one only removes its feature.

## Signals

None.

## Log events

- `subsonic.started`: startup summary, with `remote` (`off`, `stored`, `live`).
- `subsonic.transcode_token_rejected`, `subsonic.access_denied`,
  `subsonic.device_profile_unreadable`.
- `subsonic.live_search` (info): `providers`, `answered`, `late`, `songs`, `elapsed_ms`.
- `subsonic.live_search_skipped` (warn): `provider`, `flights` at the cap.
- `subsonic.live_search_provider_failed` (warn): `provider`, `code`.

## Failures

- `subsonic.not_configured`: the module was invoked before startup configuration ran.
- `subsonic.media_io`: reading a cached artwork file failed or exceeded the size cap.
- `subsonic.invalid_config`: a `[subsonic]` setting is out of range or `live_search` is on without `federated`; the message names it.
