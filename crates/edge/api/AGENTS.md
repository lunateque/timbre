# crates/edge/api

## Purpose

Native `/api/v1` wire models (including `TrackWire.container`/`codec` and
string `SyncCursor` `next_cursor` fields on sync responses), JSON response and
error envelopes, strict JSON body parsing (`deny_unknown_fields` and
`Content-Type` enforcement), lossless Unix-millisecond timestamp conversions,
strict scalar query-parameter parsers (rejecting conflicting duplicate keys),
header-only credential extraction (`X-Timbre-Key`, `Authorization: ApiKey`,
`Authorization: Bearer`, and trusted-proxy `Remote-User`/`X-Forwarded-User`),
denial rendering, and kernel-to-wire conversions used by `crates/modules/api`.

## Ports

None.

## Signals

None.

## Failures

Declares wire-level `api.*` failure codes (`api.unauthorized`,
`api.auth_conflict`, `api.auth_unsupported`, `api.throttled`, `api.forbidden`,
`api.invalid_json`, `api.invalid_param`, `api.unsupported_media_type`,
`api.serialization_failed`) used in guard denials, inbound request validation,
and response encoding fallbacks.
