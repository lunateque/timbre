<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/header-dark.svg">
  <img alt="Timbre is your own music server." src="docs/readme/header-light.svg" width="100%">
</picture>

Point Timbre at the music on your computer or NAS and listen through the apps you already use:
[Symfonium](https://symfonium.app), [Feishin](https://github.com/jeffvli/feishin),
[Amperfy](https://github.com/BLeeEZ/amperfy) and anything else that speaks
[OpenSubsonic](https://opensubsonic.netlify.app). Every feature is a module you can pull out, and the server keeps
running without it.

> **Pre-release.** The library scanner, folder view, per-device keys, listening activity, playlists, pure-Rust
> transcoding and the OpenSubsonic API (with removable legacy Subsonic XML/MD5 support) all run today; built-in HTTPS
> and `timbre init` come next before the first release. Follow the progress at [timbre.page](https://timbre.page).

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
./target/release/timbre scan                       # read the folders in timbre.toml into the library
./target/release/timbre library explain <file>     # why a track landed in its album
./target/release/timbre user add anuar --admin     # a user, with every permission
./target/release/timbre device issue anuar phone   # a key for one device, printed once
./target/release/timbre audit --since 2026-11-01   # the security journal: refusals, users and keys
./target/release/timbre serve                      # serve the OpenSubsonic API on 127.0.0.1:4533
```

Device keys are stored only as SHA-256 digests by `auth`. Legacy Subsonic password and MD5-token clients are served by
the removable `subsonic_legacy` module (encrypted at rest with a local key file); remove it to run an API-key-only JSON
server. Failed logins are throttled per address and per user, and every refused login, denied request and user or key
change lands in the journal for a year.

A minimal `timbre.toml`:

```toml
[library]
roots = ["/srv/music"]
```

On a 36,034-track library a first scan takes 62 seconds with the files already in the OS cache (6.5 minutes cold
from a hard disk), a rescan with no changes 0.6 seconds, and the idle server holds about 15 MB.

## Building

Rust 1.100 (pinned in `rust-toolchain.toml`) and a C compiler for the bundled SQLite. `just ci` runs every check CI
runs. Contributors and coding agents start at [AGENTS.md](AGENTS.md).

## License

[AGPL-3.0](LICENSE). Questions or ideas: me@lunateque.com.
