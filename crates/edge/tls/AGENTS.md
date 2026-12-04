# timbre-edge-tls

## Purpose

Built-in HTTPS termination, post-quantum cryptography policy, hot-reloading
PEM certificate loading, bounded-lifetime self-signed certificate management
(rotated on startup when approaching `renew_before` or when `self_signed_hosts`
changes) and automatic ACME certificate issuance (`TLS-ALPN-01` and `HTTP-01`)
for Timbre.

- `default = ["graviola", "aws-lc-rs", "acme"]`.
- `[tls] provider = "auto"` picks `rustls-graviola` when runtime CPU checks
  pass (`x86_64`: `aes + pclmulqdq + bmi1 + bmi2 + adx + avx + avx2`;
  `aarch64`: `neon + aes + pmull + sha2`) and falls back to `aws-lc-rs` on
  older CPUs so hybrid post-quantum key exchange (`X25519MLKEM768`) stays
  active everywhere.
- Server-side PQ preference is enforced even when a client lists classical
  groups ahead of `X25519MLKEM768` (`LazyConfigAcceptor` selects a PQ-only
  TLS 1.3 config whenever the client advertises a hybrid PQ group);
  `[tls] pq_kx = "require"` rejects classical-only clients and requires
  TLS 1.3.
- 256-bit TLS 1.3 cipher suites (`AES-256-GCM`, `ChaCha20-Poly1305`) are
  prioritized ahead of `AES-128-GCM`, with `ChaCha20-Poly1305` first on CPUs
  without hardware AES; `max_early_data_size = 0`; `require_ems = true`; TLS
  sessions expire after 6 hours and clear on certificate rotation.
- Private keys and ACME account keys are read with `O_NONBLOCK | O_NOFOLLOW`
  (Linux/BSD/macOS) or `FILE_FLAG_OPEN_REPARSE_POINT` (Windows), checked for
  regular-file / owner UID / permissive mode (Unix), wiped in `ZeroizingBytes`,
  and written atomically with Unix mode `0o600` inside a `0o700` state
  directory (on Windows, file privacy relies on parent directory ACLs).
- `LazyConfigAcceptor` isolates single-protocol `acme-tls/1` challenge
  handshakes from HTTP routes; the `http-01` responder enforces per-IP and
  global connection limits, strict CRLF/ASCII request parsing, strict token
  syntax, and fixed-domain redirection (never trusting `Host`).
- X.509 DER `Validity` parsing (`x509.rs`) is algorithm-agnostic and enforces
  RFC 5280 outer framing and time bounds (`GeneralizedTime >= 2050`).

## Ports

Implements `timbre_edge_http::TransportAcceptor` via `TlsAcceptor`; provides no
kernel ports.

## Signals

None.

## Log events

`tls.provider_selected`, `tls.cert_loaded`, `tls.cert_reloaded`,
`tls.cert_reload_failed`, `tls.non_pq_handshake`, `tls.handshake_failed`,
`tls.key_file_permissive`, `tls.acme_order_started`, `tls.acme_cert_issued`,
`tls.acme_failed`, `tls.http_challenge_listening`.

## Failures

`tls.invalid_config`, `tls.provider_unavailable`, `tls.cert_invalid`,
`tls.key_invalid`, `tls.io_failed`, `tls.acme_failed`.
