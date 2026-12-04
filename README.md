<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/header-dark.svg">
  <img alt="Timbre is your own music server." src="docs/readme/header-light.svg" width="100%">
</picture>

Point Timbre at the music on your computer or NAS and listen through the apps you already use:
[Symfonium](https://symfonium.app), [Feishin](https://github.com/jeffvli/feishin),
[Amperfy](https://github.com/BLeeEZ/amperfy) and anything else that speaks
[OpenSubsonic](https://opensubsonic.netlify.app). Every feature is a module you can pull out, and the server keeps
running without it.

> **Phase 1 complete.** Library scanning, folder browsing, per-device keys, listening activity, playlists, pure-Rust
> transcoding, the OpenSubsonic API (with removable legacy XML/MD5 support), built-in post-quantum HTTPS (`X25519MLKEM768`,
> automatic Let's Encrypt ACME) and `timbre init` all run today. Follow what comes next at [timbre.page](https://timbre.page).

## Modules

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://timbre.page/assets/readme/bank-dark.svg">
  <img alt="Timbre's modules as a bank of keys; lit keys are built. The current list is on timbre.page." src="https://timbre.page/assets/readme/bank-light.svg" width="100%">
</picture>

Each module is a crate that registers with the kernel and talks to the others only through signals and ports the
kernel defines. Removing one is a single command, and CI builds the server with each module left out.

```sh
cargo xtask module new radio      # creates crates/modules/radio and connects it
cargo xtask module remove radio   # takes it out again
```

## What runs today

```sh
cargo build --release
./target/release/timbre init --music /srv/music --admin anuar --device phone
./target/release/timbre --config timbre.toml scan
./target/release/timbre --config timbre.toml library explain <file>
./target/release/timbre --config timbre.toml audit --since 2026-11-01
./target/release/timbre --config timbre.toml serve
```

`timbre init` writes a starter `timbre.toml` (with `self-signed`, `acme`, `manual` or `none` TLS), prepares an
owner-only data directory, and optionally creates the first admin user and device key. Built-in HTTPS runs TLS 1.3
with hybrid post-quantum key exchange (`X25519MLKEM768`) preferred by default, automatic Let's Encrypt issuance
(`tls-alpn-01` or `http-01`), and hot-reloading PEM files; a hardened systemd unit lives at
[docs/timbre.service](docs/timbre.service).

Device keys are stored only as SHA-256 digests by `auth`. Legacy Subsonic password and MD5-token clients are served by
the removable `subsonic_legacy` module (encrypted at rest with a local key file); remove it to run an API-key-only JSON
server. A device key can carry a stream profile for clients that never ask for a bitrate or format
(`timbre device update <id> --max-bitrate 96 --format opus`), over the `[subsonic]` `default_max_bitrate` and
`default_format`. Failed logins are throttled per address and per user, and every refused login, denied request and
user or key change lands in the journal for a year.

A minimal `timbre.toml`:

```toml
[library]
roots = ["/srv/music"]

[tls]
enabled = true
mode = "acme"
domains = ["music.example.com"]
contact = "you@example.com"
```

On a 36,034-track library a first scan takes 62 seconds with the files already in the OS cache (6.5 minutes cold
from a hard disk), a rescan with no changes 0.6 seconds, and the idle server holds about 15 MB.

## Building

Rust 1.100 (pinned in `rust-toolchain.toml`) and a C compiler for the bundled SQLite and default TLS fallback. `just ci` runs every check CI
runs. Contributors and coding agents start at [AGENTS.md](AGENTS.md).

## License

[AGPL-3.0](LICENSE). Questions or ideas: me@lunateque.com.
