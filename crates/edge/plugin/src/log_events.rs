//! Structured log events emitted by `timbre-edge-plugin`.

use timbre_kernel::LogEvent;

/// Host is spawning or respawning a provider plugin child process.
pub const SPAWNING: LogEvent = LogEvent::new("plugin.spawning");
/// Plugin completed the `HELLO` handshake and is ready for RPC traffic.
pub const READY: LogEvent = LogEvent::new("plugin.ready");
/// One sanitized line captured from a plugin's `stderr` stream (untrusted text).
pub const STDERR: LogEvent = LogEvent::new("plugin.stderr");
/// Summary of plugin `stderr` lines dropped by the 50 lines/sec rate limiter.
pub const STDERR_DROPPED: LogEvent = LogEvent::new("plugin.stderr_dropped");
/// Fatal wire protocol or credit-window violation forced plugin termination.
pub const PROTOCOL_VIOLATION: LogEvent = LogEvent::new("plugin.protocol_violation");
/// Supervisor transitioned the plugin's [`ProviderHealth`](timbre_kernel::providers::ProviderHealth).
pub const HEALTH_CHANGED: LogEvent = LogEvent::new("plugin.health_changed");
/// Plugin failed to answer a `PING` within the configured `PONG` timeout.
pub const PING_TIMEOUT: LogEvent = LogEvent::new("plugin.ping_timeout");
/// Plugin sent a `GOAWAY` frame asking to drain and reconnect.
pub const GOAWAY_RECEIVED: LogEvent = LogEvent::new("plugin.goaway_received");
/// Plugin process exited or its transport disconnected.
pub const EXITED: LogEvent = LogEvent::new("plugin.exited");
/// Supervisor scheduled a backoff restart for a crashed plugin.
pub const RESTARTING: LogEvent = LogEvent::new("plugin.restarting");
/// Plugin crashed too many times in the sliding window and entered `Failed`.
pub const FAILED: LogEvent = LogEvent::new("plugin.failed");
/// Configured plugin executable failed SHA-256 checksum pinning.
pub const CHECKSUM_MISMATCH: LogEvent = LogEvent::new("plugin.checksum_mismatch");
/// Plugin delivered a `CREDENTIALS_UPDATED` frame processed by the host hook.
pub const CREDENTIALS_UPDATED: LogEvent = LogEvent::new("plugin.credentials_updated");
/// Late `DATA` frame arrived within the post-`CANCEL` grace period and was dropped.
pub const LATE_DATA_DROPPED: LogEvent = LogEvent::new("plugin.late_data_dropped");
/// Supervisor stopped the plugin cleanly on shutdown.
pub const SHUTDOWN: LogEvent = LogEvent::new("plugin.shutdown");
