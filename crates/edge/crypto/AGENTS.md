# crates/edge/crypto

## Purpose

The primitives every secret in the tree is built from: operating-system
random bytes, SHA-256 and HMAC-SHA256 digests, 256-bit `XChaCha20-Poly1305`
authenticated encryption, legacy MD5 token digests (for `subsonic_legacy`),
constant-time digest comparison and the lowercase base32 text form secrets
travel in. The crate knows nothing about users, devices or requests.

Base32 (RFC 4648 lowercase, no padding) over base62 or hex: one case, no
padding characters, no `0`/`O` confusion, and a third shorter than hex. The
decoder is strict - foreign bytes, impossible lengths and non-zero padding
bits are refused - so one secret has exactly one spelling and a lookup
prefix can be compared as text.

## Ports

None. `auth`, `playlists`, `stream`, `subsonic`, and `subsonic_legacy` call this edge directly.

## Signals

None.

## Failures

- `crypto.random_failed`: the operating system refused random bytes. A
  secret is never built from a fallback.
- `crypto.encoding_invalid`: the text is not canonical base32 or hex.
- `crypto.seal_failed`: authenticated encryption could not seal the plaintext.
- `crypto.open_failed`: authenticated decryption rejected the ciphertext, key or AAD.
