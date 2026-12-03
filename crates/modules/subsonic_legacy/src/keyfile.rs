//! Lazy loading and atomic creation of the legacy AEAD key file.
//!
//! Keys are stored as 64 lowercase ASCII hex characters followed by a newline.
//! New key files are written and flushed into a sibling temporary file created
//! with `create_new(true)` and Unix mode `0o600`, then published atomically via
//! `hard_link` so no concurrent reader ever sees a zero-byte or partial file.
//! Existing files are opened with non-following flags, verified to be regular
//! files matching their pre-open inode and running Unix uid, and checked for
//! permissive Unix mode bits.

use crate::failures::LegacyFailure;
use crate::log_events;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use timbre_edge_crypto::{AeadKey, ZeroizingBytes, random_bytes, seal};
use timbre_kernel::{Ctx, Fallible, log};

/// Maximum bytes read from a key file; valid files are 64 hex bytes plus newline.
const MAX_KEY_FILE_BYTES: u64 = 1024;
/// Disjoint associated data for the dummy ciphertext used during constant-work checks.
pub(crate) const DUMMY_AAD: &[u8] = b"subsonic_legacy:v1-dummy";
/// Dummy secret plaintext used to keep unknown-user checks cryptographically real.
pub(crate) const DUMMY_PLAINTEXT: &[u8] = &[0x5a; 48];

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Cached key material paired with a valid dummy sealed blob under that key.
#[derive(Clone)]
pub(crate) struct LoadedKey {
    pub(crate) key: AeadKey,
    pub(crate) dummy_blob: Vec<u8>,
}

/// Process-local lazy holder for the AEAD key.
#[derive(Default)]
pub(crate) struct KeyStore {
    loaded: Mutex<Option<LoadedKey>>,
    warned_permissive: AtomicBool,
    warned_dir: AtomicBool,
}

impl KeyStore {
    /// Return the cached key or lazily load/create it from `path`.
    pub(crate) fn get_or_load(&self, ctx: &Ctx, path: &Path) -> Fallible<LoadedKey> {
        let mut guard = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = guard.as_ref() {
            return Ok(existing.clone());
        }
        let key = load_or_create_key(ctx, path, &self.warned_permissive, &self.warned_dir)?;
        let dummy_blob = seal(&key, DUMMY_AAD, DUMMY_PLAINTEXT)?;
        let loaded = LoadedKey { key, dummy_blob };
        *guard = Some(loaded.clone());
        Ok(loaded)
    }

    /// Drop any cached key so tests can simulate key rotation on disk.
    #[cfg(test)]
    pub(crate) fn clear_for_test(&self) {
        let mut guard = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = None;
    }
}

fn load_or_create_key(
    ctx: &Ctx,
    path: &Path,
    warned_permissive: &AtomicBool,
    warned_dir: &AtomicBool,
) -> Fallible<AeadKey> {
    check_parent_dir_mode(ctx, path, warned_dir);
    match std::fs::symlink_metadata(path) {
        Ok(meta) => read_existing_key(ctx, path, &meta, warned_permissive),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            create_or_read_race(ctx, path, warned_permissive)
        }
        Err(error) => Err(key_io(path, &error)),
    }
}

fn create_or_read_race(
    ctx: &Ctx,
    path: &Path,
    warned_permissive: &AtomicBool,
) -> Fallible<AeadKey> {
    prepare_parent_dir(path)?;
    let key = AeadKey::generate()?;
    let tmp = sibling_temp(path, "key-tmp")?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).map_err(|err| key_io(&tmp, &err))?;
    let hex = key.to_hex();
    let write_res = file
        .write_all(hex.expose().as_bytes())
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(key_io(&tmp, &error));
    }

    // `hard_link` publishes the already-flushed file atomically without
    // overwriting an existing key file or leaving a 0-byte race window.
    let link_res = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    match link_res {
        Ok(()) => {
            log!(
                ctx,
                info,
                log_events::KEY_CREATED,
                path = path.display().to_string()
            );
            Ok(key)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let meta = std::fs::symlink_metadata(path).map_err(|err| key_io(path, &err))?;
            read_existing_key(ctx, path, &meta, warned_permissive)
        }
        Err(error) => Err(key_io(path, &error)),
    }
}

fn read_existing_key(
    ctx: &Ctx,
    path: &Path,
    meta: &std::fs::Metadata,
    warned_permissive: &AtomicBool,
) -> Fallible<AeadKey> {
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(LegacyFailure::KeyInvalid.boxed());
    }

    let file = open_regular_nofollow(path)?;
    let opened_meta = file.metadata().map_err(|error| key_io(path, &error))?;
    if !opened_meta.file_type().is_file()
        || is_windows_reparse_point(&opened_meta)
        || !same_inode(meta, &opened_meta)
    {
        return Err(LegacyFailure::KeyInvalid.boxed());
    }
    verify_owner(path, &opened_meta)?;
    check_unix_mode(ctx, path, &opened_meta, warned_permissive);

    let mut raw = Vec::new();
    let read_res = file.take(MAX_KEY_FILE_BYTES + 1).read_to_end(&mut raw);
    let raw = ZeroizingBytes::new(raw);
    read_res.map_err(|error| key_io(path, &error))?;
    if u64::try_from(raw.expose().len()).unwrap_or(u64::MAX) > MAX_KEY_FILE_BYTES {
        return Err(LegacyFailure::KeyInvalid.boxed());
    }
    let text = std::str::from_utf8(raw.expose()).map_err(|_| LegacyFailure::KeyInvalid.boxed())?;
    AeadKey::from_hex(text.trim()).map_err(|_| LegacyFailure::KeyInvalid.boxed())
}

fn open_regular_nofollow(path: &Path) -> Fallible<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "x86", target_arch = "riscv64")
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        const O_NONBLOCK: i32 = 0o000_4000;
        const O_NOFOLLOW: i32 = 0o040_0000;
        opts.custom_flags(O_NONBLOCK | O_NOFOLLOW);
    }
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        const O_NONBLOCK: i32 = 0o000_4000;
        const O_NOFOLLOW: i32 = 0o010_0000;
        opts.custom_flags(O_NONBLOCK | O_NOFOLLOW);
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        const O_NONBLOCK: i32 = 0x0004;
        const O_NOFOLLOW: i32 = 0x0100;
        opts.custom_flags(O_NONBLOCK | O_NOFOLLOW);
    }
    opts.open(path).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            key_io(path, &error)
        } else if is_eloop(&error) {
            // `ELOOP` on a swapped symlink reports as KeyInvalid.
            LegacyFailure::KeyInvalid.boxed()
        } else {
            key_io(path, &error)
        }
    })
}

fn is_eloop(error: &std::io::Error) -> bool {
    #[cfg(target_os = "linux")]
    {
        error.raw_os_error() == Some(40)
    }
    #[cfg(target_os = "macos")]
    {
        error.raw_os_error() == Some(62)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = error;
        false
    }
}

fn sibling_temp(path: &Path, tag: &str) -> Fallible<PathBuf> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let rand = random_bytes::<8>()?;
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{tag}-{}-{seq}-", std::process::id()));
    for byte in rand {
        name.push(format!("{byte:02x}"));
    }
    Ok(PathBuf::from(name))
}

fn prepare_parent_dir(path: &Path) -> Fallible {
    let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Ok(());
    };
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(parent).map_err(|err| key_io(parent, &err))
}

#[cfg(unix)]
fn verify_owner(path: &Path, opened_meta: &std::fs::Metadata) -> Fallible {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    #[cfg(target_os = "linux")]
    if let Ok(self_meta) = std::fs::metadata("/proc/self") {
        // Permit files owned by the running user or by root (uid 0, e.g. a
        // root:timbre 0440 mounted secret file).
        if opened_meta.uid() != self_meta.uid() && opened_meta.uid() != 0 {
            return Err(LegacyFailure::KeyInvalid.boxed());
        }
        return Ok(());
    }
    let probe = sibling_temp(path, "owner-probe")?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true).mode(0o600);
    let file = match opts.open(&probe) {
        Ok(file) => file,
        // Read-only secret mounts cannot create a probe file; fail closed on
        // all other errors (including `AlreadyExists`) and never unlink a path
        // this process did not create.
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            return Ok(());
        }
        Err(_) => return Err(LegacyFailure::KeyInvalid.boxed()),
    };
    let probe_uid = file.metadata().map(|m| m.uid());
    drop(file);
    let _ = std::fs::remove_file(&probe);
    let probe_uid = probe_uid.map_err(|err| key_io(&probe, &err))?;
    if opened_meta.uid() != probe_uid {
        return Err(LegacyFailure::KeyInvalid.boxed());
    }
    Ok(())
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "signature matches the Unix ownership verification helper"
)]
fn verify_owner(_path: &Path, _opened_meta: &std::fs::Metadata) -> Fallible {
    Ok(())
}

#[cfg(unix)]
fn check_parent_dir_mode(ctx: &Ctx, path: &Path, warned_dir: &AtomicBool) {
    use std::os::unix::fs::PermissionsExt;
    let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return;
    };
    let Ok(meta) = std::fs::metadata(parent) else {
        return;
    };
    let mode = meta.permissions().mode();
    if mode & 0o022 != 0 && !warned_dir.swap(true, Ordering::Relaxed) {
        log!(
            ctx,
            warn,
            log_events::KEY_DIR_PERMISSIVE,
            path = parent.display().to_string(),
            mode = format!("{:04o}", mode & 0o7777),
        );
    }
}

#[cfg(not(unix))]
fn check_parent_dir_mode(_ctx: &Ctx, _path: &Path, _warned_dir: &AtomicBool) {}

#[cfg(unix)]
fn check_unix_mode(
    ctx: &Ctx,
    path: &Path,
    meta: &std::fs::Metadata,
    warned_permissive: &AtomicBool,
) {
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode();
    if mode & 0o077 != 0 && !warned_permissive.swap(true, Ordering::Relaxed) {
        log!(
            ctx,
            warn,
            log_events::KEY_FILE_PERMISSIVE,
            path = path.display().to_string(),
            mode = format!("{:04o}", mode & 0o7777),
        );
    }
}

#[cfg(not(unix))]
fn check_unix_mode(
    _ctx: &Ctx,
    _path: &Path,
    _meta: &std::fs::Metadata,
    _warned_permissive: &AtomicBool,
) {
}

#[cfg(unix)]
fn same_inode(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_inode(_a: &std::fs::Metadata, _b: &std::fs::Metadata) -> bool {
    true
}

#[cfg(windows)]
fn is_windows_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
const fn is_windows_reparse_point(_meta: &std::fs::Metadata) -> bool {
    false
}

fn key_io(path: &Path, error: &std::io::Error) -> Box<dyn timbre_kernel::Failure> {
    LegacyFailure::KeyIo {
        reason: format!("{}: {error}", path.display()),
    }
    .boxed()
}
