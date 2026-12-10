//! Structured log events emitted by `timbre-edge-fetch`.

use timbre_kernel::LogEvent;

/// An outbound HTTP/HTTPS fetch finished; logs `host`, `path` (never query),
/// `status`, `bytes` and `elapsed_ms`.
pub const FETCH_COMPLETED: LogEvent = LogEvent::new("fetch.completed");

/// The SSRF or policy guard rejected an outbound URL or resolved IP address.
pub const FETCH_BLOCKED: LogEvent = LogEvent::new("fetch.blocked");

/// An outbound fetch aborted due to transport, timeout, redirect or size limits.
pub const FETCH_FAILED: LogEvent = LogEvent::new("fetch.failed");

/// An outbound fetch followed an HTTP redirect hop.
pub const FETCH_REDIRECT: LogEvent = LogEvent::new("fetch.redirect");

/// An outbound fetch opened an HTTP CONNECT or `SOCKS5h` tunnel via an admin proxy.
pub const FETCH_PROXY_TUNNEL: LogEvent = LogEvent::new("fetch.proxy_tunnel");

/// An active HLS stream re-resolved its manifest after an upstream expiry status.
pub const FETCH_HLS_REFRESH: LogEvent = LogEvent::new("fetch.hls_refresh");
