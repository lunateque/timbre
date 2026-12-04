# crates/modules/api

## Purpose

Thin, removable native HTTP/JSON API module serving `/api/v1/...`. Owns no
tables, migrations, or business logic: every route translates HTTP requests and
JSON payloads directly against kernel ports (`Catalog`, `Media`, `Artwork`,
`Folders`, `Playlists`, `Activity`, `Directory`, `DeviceControl`) using
`timbre-edge-api` and `timbre-edge-byteserve` (including shared RFC 9110
`If-None-Match` evaluation, multi-track `pl-<id>` artwork lookahead, strict
`SyncCursor` bootstrap/delta pagination, and conservative `/decision`
capabilities where omitted `direct_play_codecs` only direct-plays under
explicit `StreamFormat::Raw` and forced `StreamFormat::Transcode` overrides
`transcode_targets`).

## Ports

Consumes optional kernel ports `Catalog`, `Media`, `Artwork`, `Folders`,
`Playlists`, `Activity`, `Directory`, and `DeviceControl`. Every endpoint
tolerates absent ports by answering `501 api.unavailable` in the JSON error
envelope, and `GET /api/v1/capabilities` dynamically reports registered auth
modes and modules.

## Config (`[api]`)

- `max_cover_art_size`: default `2048`, range `1..=8192`; larger artwork `size`
  queries are clamped to this ceiling.
- `default_max_bitrate`: unset by default, range `6..=1411` kbps; fallback
  streaming bitrate ceiling after request parameters and device profile.
- `default_format`: unset by default, one of `opus`, `mp3`, `aac`, `raw`;
  fallback streaming format after request parameters and device profile.

## Signals

Subscribes to `Started` to log `api.started`.

## Log events

- `api.started` (`STARTED`, info): startup summary of `/api/v1` configuration;
  field `max_cover_art_size`.
- `api.request_failed` (`REQUEST_FAILED`, warn): a port or blocking handler
  returned a server failure (`status >= 500`); fields `code`, `status`.
- `api.device_profile_unreadable` (`DEVICE_PROFILE_UNREADABLE`, warn): looking
  up the caller's device stream profile failed and server defaults were used;
  fields `device`, `code`.

## Failures

- `api.not_configured`: startup configuration has not run yet.
- `api.invalid_config`: a `[api]` setting is out of range.
- `api.unavailable`: a required optional port is not registered on this server.
- `api.not_found`: the requested resource or artwork was not found.
- `api.media_io`: reading a cached artwork file failed or exceeded the size cap.
- `api.busy`: cover-art decoding concurrency cap reached (`503`).
