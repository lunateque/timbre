# timbre-edge-plugin

## Purpose

Framed multiplexed stdio host, credit-based per-stream flow controller, bounded
`stderr` drainer, SHA-256 binary pinner, and crash-isolating process supervisor
for out-of-process `timbre-provider-v1` music provider plugins.

- 12-byte little-endian framing (`u32 len | u8 type | u8 flags | u16 reserved(=0) | u32 stream_id`)
  with strict fail-fast validation before payload allocation: `DATA <= 16 KiB`,
  control frames `<= 1 MiB`, `flags & !0x01 == 0`, `reserved == 0`, `TPV1`
  magic on `HELLO`, and strict zero/odd/even stream-id parity rules.
- Credit-based per-stream flow control with NO connection-level window:
  256 KiB initial window per stream, 64 KiB refill threshold (`WINDOW`), hard
  ceiling of 32 concurrent `DATA` streams (8 MiB RAM per plugin, 33rd returns
  `503 plugin.busy`), window overrun terminates and restarts the plugin, and a
  5-second post-`CANCEL` grace window drops late `DATA` frames without error.
- Priority writer sends control frames ahead of everything else and allocates
  monotonic odd stream ids without reuse, emitting `GOAWAY` before wrapping.
- Non-blocking `stdout` reader dispatches unary RPC oneshots, coalesced
  credit-bounded `DATA` buffers, and bounded plugin-initiated
  `CREDENTIALS_UPDATED` hooks without ever blocking on a slow consumer.
- Dedicated `stderr` drainer caps lines at 8 KiB without unbounded buffering,
  sanitizes control characters as untrusted text, and rate-limits to 50
  lines/sec with dropped counters.
- Supervisor pins plugin executables by constant-time SHA-256 verification
  before every spawn, runs `HELLO` handshake validation against kernel
  `ProviderId`, runs `PING`/`PONG` liveness probes (`kill` + `wait` on timeout),
  enforces request deadlines with automatic `CANCEL` on timeout or future drop,
  restarts with exponential backoff (`1s..60s`), and transitions to
  `ProviderHealth::Failed` after 5 crashes within 5 minutes.

Items may carry an optional boolean `archivable`; only a JSON `true` sets
`EntitySnapshot::archivable`, anything else reads as `false` (a mistyped
value lands in `ext`).

## Ports

None; consumed by the `providers` module to host external provider plugins.
`DataStream` implements `timbre_kernel::http::Chunks`.

## Signals

None.

## Log events

`plugin.spawning`, `plugin.ready`, `plugin.stderr`, `plugin.stderr_dropped`,
`plugin.protocol_violation`, `plugin.health_changed`, `plugin.ping_timeout`,
`plugin.goaway_received`, `plugin.exited`, `plugin.restarting`, `plugin.failed`,
`plugin.checksum_mismatch`, `plugin.credentials_updated`,
`plugin.late_data_dropped`, `plugin.shutdown`.

## Failures

`plugin.protocol_error`, `plugin.checksum_mismatch`, `plugin.invalid_config`,
`plugin.spawn_failed`, `plugin.handshake_failed`, `plugin.timeout`,
`plugin.cancelled`, `plugin.busy`, `plugin.unavailable`, `plugin.failed`,
`plugin.rpc_error`, `plugin.not_found`, `plugin.io_error`,
`plugin.relink_required` (`409`: the plugin answered `401`, its upstream
rejected the account's credential; `401` stays reserved for Timbre's own
auth).
