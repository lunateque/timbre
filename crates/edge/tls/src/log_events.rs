//! Structured log events emitted by `timbre-edge-tls`.

use timbre_kernel::LogEvent;

/// The TLS crypto provider and policy selected at startup.
pub const PROVIDER_SELECTED: LogEvent = LogEvent::new("tls.provider_selected");
/// Initial certificate chain loaded into the TLS acceptor.
pub const CERT_LOADED: LogEvent = LogEvent::new("tls.cert_loaded");
/// Certificate chain hot-reloaded on disk without restarting the server.
pub const CERT_RELOADED: LogEvent = LogEvent::new("tls.cert_reloaded");
/// Hot-reload failed; the previous valid certificate stays active.
pub const CERT_RELOAD_FAILED: LogEvent = LogEvent::new("tls.cert_reload_failed");
/// An incoming TLS handshake failed or timed out before HTTP framing.
pub const HANDSHAKE_FAILED: LogEvent = LogEvent::new("tls.handshake_failed");
/// A client negotiated a classical (non-PQ) key-exchange group under `pq_kx = "prefer"`.
pub const NON_PQ_HANDSHAKE: LogEvent = LogEvent::new("tls.non_pq_handshake");
/// A pre-existing TLS private key file had group or world Unix permissions.
pub const KEY_FILE_PERMISSIVE: LogEvent = LogEvent::new("tls.key_file_permissive");
/// An ACME certificate order started.
pub const ACME_ORDER_STARTED: LogEvent = LogEvent::new("tls.acme_order_started");
/// An ACME certificate was issued, stored and activated.
pub const ACME_CERT_ISSUED: LogEvent = LogEvent::new("tls.acme_cert_issued");
/// An ACME issuance or renewal attempt failed and will be retried.
pub const ACME_FAILED: LogEvent = LogEvent::new("tls.acme_failed");
/// The HTTP-01 challenge listener bound its address.
pub const HTTP_CHALLENGE_LISTENING: LogEvent = LogEvent::new("tls.http_challenge_listening");
