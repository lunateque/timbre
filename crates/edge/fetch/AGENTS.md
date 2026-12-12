# timbre-edge-fetch

## Purpose

Outbound DNS-pinned, SSRF-guarded HTTP/HTTPS fetcher and pure HLS media-playlist
parser/streamer for Timbre remote providers, artwork fetching and internet radio.

- Enforces HTTPS-only by default (`FetchPolicy::allow_http` defaults to `false`),
  strict destination port allowlisting (`443`, plus `80` when HTTP is enabled and
  any explicitly listed `allowed_ports`), and optional exact / `*.domain.tld`
  host allowlisting (`fetch_hosts`). `any_public_host` waives the allowlist on
  direct fetches for admin-curated URLs (internet radio) and keeps every
  address, port and scheme check.
- Rejects all non-global IPv4 and IPv6 ranges (RFC 1918, loopback, link-local,
  cloud metadata `169.254.169.254`, CGNAT, ULA, multicast, reserved/broadcast,
  IPv4-mapped `::ffff:0:0/96` unwrapped, NAT64 `64:ff9b::/96` unwrapped).
- Resolves DNS once per hop via `tokio::net::lookup_host`, rejects the hop if
  ANY resolved address is forbidden, pins the first verified `SocketAddr`, and
  connects `tokio::net::TcpStream::connect(pinned_addr)` directly without
  connector-side DNS re-resolution.
- Gives each TCP connect plus TLS handshake a 4 s attempt inside the hop
  deadline; a stalled attempt is retried on a fresh socket to the next pinned
  address, and the last attempt that fits gets the rest of the deadline.
- Wraps HTTPS connections directly with `tokio-rustls` (`webpki-roots` +
  `aws-lc-rs`, explicit SNI `ServerName`), offers ALPN `h2` then `http/1.1`,
  and speaks `hyper::client::conn::http2` or `http1` accordingly.
- Keeps direct connections warm in one process-wide pool keyed by scheme, host,
  port and peer address: an HTTP/2 connection carries concurrent requests, an
  HTTP/1.1 one goes back to the pool once its body is read, and both close after
  60 s idle (8 idle HTTP/1.1 connections per peer, 256 peers). Every request
  still runs the full URL, port, host and DNS-pinned address checks first and
  reuses only a connection whose peer is among the addresses it just verified.
  A burst of cold requests to one host waits up to one 4 s attempt for the
  first handshake so an HTTP/2 host gets one connection. A request that fails
  on a pooled connection before its response head is sent again on a fresh
  one, which is safe because every request is a GET or HEAD. Proxied
  requests are never pooled.
- Follows at most 5 redirect hops (`301`, `302`, `303`, `307`, `308`),
  re-running URL, port, host allowlist and DNS-pinned SSRF checks on every hop,
  and strips all plugin-supplied headers on cross-origin redirects.
- Filters forbidden hop-by-hop/framing/`proxy-*` plugin headers, rejects CR/LF,
  caps plugin headers at 8 KiB, stores plugin headers in `Secret`, and never
  logs query strings or headers.
- Parses HLS media playlists (`parse_media_playlist`), rejects master playlists,
  live playlists (unless `allow_live` is enabled), and encrypted playlists
  (`#EXT-X-KEY` with `METHOD != NONE`), computes O(segments) `#EXTINF` seeks
  (`seek_segment`), and streams raw-copy containers (`Mp3`, `Adts`, `Fmp4` with
  `#EXT-X-MAP` prepended) through the same SSRF-guarded `Fetcher` with
  `FormatChanged` detection on playlist refresh.

## Ports

None; provides outbound HTTP/HTTPS fetching (`Fetcher`) and HLS helpers to edge
crates and modules.

## Signals

None.

## Log events

`fetch.completed`, `fetch.blocked`, `fetch.failed`, `fetch.redirect`.

## Failures

`fetch.invalid_url`, `fetch.scheme_forbidden`, `fetch.port_forbidden`,
`fetch.host_forbidden`, `fetch.address_forbidden`, `fetch.dns_failed`,
`fetch.invalid_header`, `fetch.too_many_redirects`, `fetch.connect_failed`,
`fetch.tls_failed`, `fetch.timeout`, `fetch.response_too_large`,
`fetch.upstream_error`, `fetch.playlist_invalid`,
`fetch.master_playlist_unsupported`, `fetch.live_playlist_unsupported`,
`fetch.drm_encrypted`, `fetch.unsupported_container`, `fetch.format_changed`.
