# timbre-stream

## Purpose

Protocol-independent audio delivery and on-the-fly transcoding. Serves stored
library tracks directly over verified open file descriptors or transcodes them
on the fly to Ogg Opus, MP3, or ADTS AAC-LC through `timbre-edge-codec`,
propagating post-seek `actual_start` on both full and `head_only` responses.

All byte streams are step-driven pull `Chunks` with 1-step blocking prefetch and
zero parked threads when paused. Global and per-user concurrency permits bound
active direct streams (including lightweight zero-offset `head_only` probes
without exact-length MP3/Opus scanning) and transcodes (including seeking
`head_only` probes with `time_offset > 0` and exact-length MP3/Opus `head_only`
probes with `estimate_content_length = true`) independently, staying held
across in-flight blocking steps until file handles and encoders drop. An RAII
`Ledger` emits `stream.audio_served` once per request on completion, error, or
early drop.

## Config (`[stream]`)

All keys reject unknown fields (`deny_unknown_fields`) and are validated during
`Registry::config_check` (`TIMBRE_STREAM__<KEY>` env overrides apply):

- `max_concurrent_transcodes`: default `min(available_parallelism, 4)`, range `1..=64`
- `max_transcodes_per_user`: default `4` (lower on multi-user servers to reserve slots across users), range `1..=32`
- `max_concurrent_direct`: default `256`, range `1..=4096`
- `max_direct_per_user`: default `16`, range `1..=256`
- `default_opus_kbps`: default `128`, range `6..=510`
- `default_mp3_kbps`: default `128`, range `32..=320`
- `default_aac_kbps`: default `128`, range `32..=320`

## Ports

- Provides `timbre_kernel::media::Media`.
- Optionally reads `timbre_kernel::catalog::Catalog`; returns `503 stream.catalog_unavailable` when absent.
- Optionally reads `timbre_kernel::entities::Entities`: a remote track id whose
  canonical entity has a local source for the caller (`Entities::local_source`)
  is opened, probed, decided and transcoded as that local file under the same
  id, with full range support. A linked file that has vanished (`404`) falls
  back to the remote source.

## Signals

None.

## Log events

- `stream.audio_served` (`AUDIO_SERVED`, info): emitted once per request on drop with `track`, `client` (clipped to 120 bytes), `mode` (`direct` | `transcode`), `codec`, `bitrate_kbps`, `outcome`, `range`, `bytes_handed`, `ttfb_ms`, `total_ms`, `end` (`done` | `aborted` | `error`), and optional `user` when authenticated.
- `stream.length_mismatch` (`LENGTH_MISMATCH`, warn): emitted when a container header disagreed with decoded audio length and the exact-length transcode backstop padded or closed cleanly at the predicted budget (`track`, `codec`).
- `stream.overloaded` (`OVERLOADED`, warn): emitted when a concurrency permit cap refused a request (`pool`, `scope`, `limit`, optional `user`).

- `stream.source_substituted` (`SOURCE_SUBSTITUTED`, info): a remote id is served from its linked local file (`track`, `local`).
- `stream.local_link_failed` (`LOCAL_LINK_FAILED`, warn): the local link lookup failed and the remote source was used (`track`, `code`).

## Failures

- `stream.not_configured` (`503`): module invoked before configuration ran.
- `stream.invalid_config` (`500`): `[stream]` config key out of range.
- `stream.catalog_unavailable` (`503`): no `Catalog` port is registered.
- `stream.overloaded` (`503`): global or per-user permit cap reached.
- `stream.io` (`500`): I/O error reading a media file.
- `stream.truncated` (`500`): direct-served file shrank mid-stream.
- Forwards `codec.*` and `library.*` failures from underlying operations.
