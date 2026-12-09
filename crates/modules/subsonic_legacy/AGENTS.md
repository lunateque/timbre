# timbre-subsonic_legacy

## Purpose

Removable legacy compatibility layer for older Subsonic clients that cannot use
OpenSubsonic `apiKey` authentication, JSON responses, or modern ID3 endpoints.

This module maintains encrypted at-rest copies of issued device secrets in its
own `subsonic_legacy_secrets` SQLite table, sealed with 256-bit
`XChaCha20-Poly1305` AEAD under a key stored in `[subsonic_legacy].key_file`
(default `<server.data_dir>/subsonic_legacy.key`, created atomically with
owner-only permissions on first use). Using those copies, it provides the
`Password` credential kind (plaintext `p` and `p=enc:<hex>`) and the
`subsonic.legacy_token` scheme (`u`+`t`+`s` MD5 token), verifies live user
permissions and device expiry against `Directory`, provides XML 1.0 response
rendering through `SubsonicXml`, and serves the legacy endpoints `search2`,
`getAlbumList`, and `getStarred`.

Removing this module leaves the modern `subsonic` module intact (JSON by
default, `apiKey` authentication only, legacy endpoints answered as unsupported)
and leaves `subsonic_legacy_secrets` ready for `timbre db prune`.

```toml
[subsonic_legacy]
key_file = "data/subsonic_legacy.key" # optional; defaults to <server.data_dir>/subsonic_legacy.key
```

Also optionally reads `[subsonic].append_album_version` (default `false`) so
legacy album listings match the display titles of `subsonic` when both modules
are enabled.

## Ports

- Provides `timbre_edge_subsonic::SubsonicXml`.
- Registers credential providers for `CredentialKind::Password` and
  `CredentialKind::Scheme(timbre_edge_subsonic::LEGACY_TOKEN_SCHEME)`.
- Optionally consumes `timbre_kernel::directory::Directory`,
  `timbre_kernel::catalog::Catalog`, and `timbre_kernel::activity::Activity`.
- Uses `timbre_edge_sqlite::SharedDatabase` and `timbre_edge_config::Config`.

## Signals

- Subscribes to `timbre_kernel::signals::DeviceIssued` to encrypt and store a
  recoverable copy of the issued device secret bound to `(user, device)` up to
  64 active copies per user (reissuing an existing device succeeds at the cap;
  at the cap, expired or offline-revoked copies are reclaimed via `Directory`
  before rejecting overflow copies so older active devices are never silently
  locked out).
- Subscribes to `timbre_kernel::signals::DeviceRevoked` to delete the stored
  copy for that device.
- Subscribes to `timbre_kernel::signals::UserRemoved` and
  `timbre_kernel::signals::UserAdded` to delete all stored copies for that user.

## Failures

- `subsonic_legacy.invalid_config`: `[subsonic_legacy].key_file` is empty.
- `subsonic_legacy.key_invalid`: the key file is a symlink, not a regular file,
  owned by another Unix user, or does not contain a valid 64-character
  hexadecimal 256-bit key.
- `subsonic_legacy.key_io`: the key file or its parent directory could not be
  created, read, or written.
- `subsonic_legacy.not_configured`: no shared database resource was installed
  or startup configuration validation has not run.
- `subsonic_legacy.response_too_large`: a rendered XML 1.0 payload exceeded the
  16 MiB response cap.
- `subsonic_legacy.device_limit_reached`: storing another legacy secret copy
  would exceed the 64-device per-user verification cap.
