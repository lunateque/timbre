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
`Media`, `Radio`, and optional `SubsonicXml`. Tolerates any absent port per the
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

## Signals

None.

## Failures

- `subsonic.not_configured`: the module was invoked before startup configuration ran.
- `subsonic.media_io`: reading a cached artwork file failed or exceeded the size cap.
- `subsonic.invalid_config`: a `[subsonic]` setting is out of range; the message names it.
