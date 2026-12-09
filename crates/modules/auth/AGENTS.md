# timbre-auth

## Purpose

Users, their permissions, and the device secrets that speak for them. The
module stores users in `auth_users`, their granted permissions in
`auth_user_permissions` and one row per issued device in `auth_devices`,
answers `CredentialKind::ApiKey` checks for the kernel, and owns the `user`
and `device` commands.

List commands write to stdout regardless of the log filter. The directory
skips an invalid stored account name and warns once per name per process.
Device labels contain 1–64 characters (no Unicode controls or format
characters); default and explicit expiry are 1–36500 days; each user may hold
at most 64 devices (reissuing an existing device succeeds at the cap).

A key reads `<prefix>_<secret>`: thirteen base32 characters that find the
row, an underscore, and fifty-two that prove it. Only the SHA-256 digest of
the whole key is stored, so the database alone cannot authenticate anybody.
Every completed verification path does one digest and one constant-time
comparison, including malformed keys and unknown prefixes. The device
lookup and its user's permission reads share a SQLite snapshot.

`device issue` prints the secret once, after the row is committed: a write
that cannot reach stdout (a closed pipe, a full disk) leaves the device
issued with a secret nobody holds. `device reissue <id>` replaces that
secret and prints the new one; `device revoke <id>` removes the device.

A device also carries a stream profile for clients that send no `maxBitRate`
or `format` (Ultrasonic sends neither): `device issue ... [--max-bitrate
<kbps>] [--format <opus|mp3|aac|raw>]` sets it, `device update <id>
[--max-bitrate <kbps|none>] [--format <...|none>]` changes or clears either
field, and a reissue keeps it. The bitrate range is `6..=1411`. The accepted
key's `Identity` names its device, and `Directory::device` returns the
profile; `subsonic` applies it under the client's own parameters and over
`[subsonic]` defaults.

## Ports

- Provides `timbre_kernel::directory::Directory`: lists users and devices for
  anything that needs to show them, and looks up one device with its stream
  profile.
- Provides `timbre_kernel::directory::DeviceControl`: revokes a user's device
  (failing closed with `403 auth.forbidden` when `Ctx::principal()` is absent,
  enforcing owner-or-admin, pre-validating `device_id` before locking SQLite,
  verifying device ownership, logging `auth.device_revoked`, and publishing
  `DeviceRevoked`).
- Provides the kernel's `CredentialProvider` for `CredentialKind::ApiKey`.
- Uses `timbre_edge_sqlite::SharedDatabase` and `timbre_edge_config::Config`;
  without either, registration still succeeds and the commands report
  `auth.not_configured`.

## Signals

Publishes `UserAdded`, `UserRemoved`, `PermissionsChanged`, `DeviceIssued`
(the only signal that carries the one-time secret) and `DeviceRevoked`.
Signals identify users by canonical name. Revoking a stored permission is
allowed even when no registered module still declares it. Subscribes to nothing.

## Failures

`kernel.usage` for malformed commands; `auth.invalid_config`,
`auth.stored_user_invalid`, `auth.not_found`, `auth.forbidden`,
`auth.exists`, `auth.unknown_permission`, `auth.device_limit_reached`,
and `auth.not_configured`.
The `Directory` port pages its lists and uses `kernel.page_too_large` for
oversize pages and `kernel.cursor_invalid` for malformed cursors; the CLI
lists take no paging arguments and walk every page themselves, in one
read transaction.
