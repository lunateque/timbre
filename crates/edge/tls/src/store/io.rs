//! Low-level bounded PEM/secret file reads, symlink/reparse-point refusal,
//! Unix owner & mode auditing, and atomic owner-only file replacement.

#[cfg(unix)]
use crate::log_events;
use crate::store::{cert_err, io_err, key_err};
use std::fs::{File, OpenOptions};
use std::io::Read;
#[cfg(feature = "acme")]
use std::io::Write;
use std::path::Path;
#[cfg(feature = "acme")]
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
#[cfg(feature = "acme")]
use std::sync::atomic::AtomicU64;
#[cfg(any(unix, feature = "acme"))]
use std::sync::atomic::Ordering;
use timbre_edge_crypto::ZeroizingBytes;
#[cfg(feature = "acme")]
use timbre_edge_crypto::random_bytes;
#[cfg(unix)]
use timbre_kernel::LogValue;
use timbre_kernel::{Ctx, Fallible};

/// Maximum bytes read from a certificate chain PEM file (1 MiB).
const MAX_CERT_FILE_BYTES: u64 = 1024 * 1024;
/// Maximum bytes read from a private key or account secret file (128 KiB).
const MAX_KEY_FILE_BYTES: u64 = 128 * 1024;

#[cfg(feature = "acme")]
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Ensure parent directory exists (Unix `0o700`) and write `contents`
/// atomically with Unix mode `0o600` (if `secret`) or `0o644`.
#[cfg(feature = "acme")]
pub(super) fn write_atomic(path: &Path, contents: &[u8], secret: bool) -> Fallible {
    prepare_private_dir(path)?;
    let tmp = sibling_temp(path)?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(if secret { 0o600 } else { 0o644 });
    }
    #[cfg(not(unix))]
    let _ = secret;
    let mut file = opts.open(&tmp).map_err(|err| io_err(&tmp, &err))?;
    let res = file.write_all(contents).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(io_err(&tmp, &err));
    }
    if let Err(err) = replace_file(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io_err(path, &err));
    }
    sync_parent_dir(path);
    Ok(())
}

#[cfg(feature = "acme")]
fn replace_file(tmp: &Path, dest: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        // On Windows `std::fs::rename` replaces an existing destination
        // atomically; retry briefly on transient antivirus/reader sharing
        // locks rather than deleting `dest` first.
        for attempt in 0..4_u64 {
            match std::fs::rename(tmp, dest) {
                Ok(()) => return Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied && attempt < 3 => {
                    std::thread::sleep(std::time::Duration::from_millis(10 * (attempt + 1)));
                }
                Err(err) => return Err(err),
            }
        }
        std::fs::rename(tmp, dest)
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(tmp, dest)
    }
}

#[cfg(all(feature = "acme", unix))]
fn sync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && let Ok(dir) = File::open(parent)
    {
        let _ = dir.sync_all();
    }
}

#[cfg(all(feature = "acme", not(unix)))]
fn sync_parent_dir(_path: &Path) {}

pub(super) fn read_cert_file(path: &Path) -> Fallible<Vec<u8>> {
    let file = open_nonblocking(path, false)?;
    let meta = file.metadata().map_err(|err| io_err(path, &err))?;
    if !meta.file_type().is_file() {
        return Err(cert_err("certificate path is not a regular file"));
    }
    let mut raw = Vec::new();
    file.take(MAX_CERT_FILE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|err| io_err(path, &err))?;
    if u64::try_from(raw.len()).unwrap_or(u64::MAX) > MAX_CERT_FILE_BYTES {
        return Err(cert_err("certificate file exceeds 1 MiB cap"));
    }
    Ok(raw)
}

pub(crate) fn read_key_file(
    ctx: &Ctx,
    path: &Path,
    warned_permissive: &AtomicBool,
) -> Fallible<ZeroizingBytes> {
    let pre_meta = std::fs::symlink_metadata(path).map_err(|err| io_err(path, &err))?;
    if pre_meta.file_type().is_symlink() || !pre_meta.file_type().is_file() {
        return Err(key_err(
            "private key path must be a regular file, not a symlink",
        ));
    }
    let file = open_nonblocking(path, true)?;
    let opened = file.metadata().map_err(|err| io_err(path, &err))?;
    if !opened.file_type().is_file()
        || is_windows_reparse_point(&opened)
        || !same_inode(&pre_meta, &opened)
    {
        return Err(key_err("private key changed or is not a regular file"));
    }
    check_key_unix_safety(ctx, path, &opened, warned_permissive)?;

    // Pre-allocate to avoid unzeroized intermediate heap reallocations.
    let cap = usize::try_from(opened.len().min(MAX_KEY_FILE_BYTES))
        .unwrap_or(0)
        .saturating_add(1);
    let mut raw = Vec::with_capacity(cap);
    let read_res = file.take(MAX_KEY_FILE_BYTES + 1).read_to_end(&mut raw);
    let raw = ZeroizingBytes::new(raw);
    read_res.map_err(|err| io_err(path, &err))?;
    if u64::try_from(raw.expose().len()).unwrap_or(u64::MAX) > MAX_KEY_FILE_BYTES {
        return Err(key_err("private key file exceeds 128 KiB cap"));
    }
    Ok(raw)
}

fn open_nonblocking(path: &Path, nofollow: bool) -> Fallible<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    if nofollow {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    apply_unix_open_flags(&mut opts, nofollow);
    opts.open(path).map_err(|err| {
        if nofollow && is_eloop(&err) {
            key_err("private key path is a symlink")
        } else {
            io_err(path, &err)
        }
    })
}

#[cfg(unix)]
fn apply_unix_open_flags(opts: &mut OpenOptions, nofollow: bool) {
    use std::os::unix::fs::OpenOptionsExt as _;
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "s390x",
            target_arch = "loongarch64"
        )
    ))]
    let (nonblock, nofollow_flag) = (0o000_4000_i32, 0o040_0000_i32);
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc64"
        )
    ))]
    let (nonblock, nofollow_flag) = (0o000_4000_i32, 0o010_0000_i32);
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    let (nonblock, nofollow_flag) = (0x0004_i32, 0x0100_i32);
    #[cfg(not(any(
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "x86",
                target_arch = "riscv64",
                target_arch = "s390x",
                target_arch = "loongarch64",
                target_arch = "aarch64",
                target_arch = "arm",
                target_arch = "powerpc64"
            )
        ),
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    let (nonblock, nofollow_flag) = (0_i32, 0_i32);

    let flags = if nofollow {
        nonblock | nofollow_flag
    } else {
        nonblock
    };
    if flags != 0 {
        opts.custom_flags(flags);
    }
}

fn is_eloop(error: &std::io::Error) -> bool {
    #[cfg(target_os = "linux")]
    {
        error.raw_os_error() == Some(40)
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        error.raw_os_error() == Some(62)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    {
        let _ = error;
        false
    }
}

#[cfg(feature = "acme")]
fn prepare_private_dir(path: &Path) -> Fallible {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(parent).map_err(|err| io_err(parent, &err))
}

#[cfg(feature = "acme")]
fn sibling_temp(path: &Path) -> Fallible<PathBuf> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let rand = random_bytes::<8>()?;
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".tls-tmp-{}-{seq}-", std::process::id()));
    for byte in rand {
        name.push(format!("{byte:02x}"));
    }
    Ok(PathBuf::from(name))
}

#[cfg(unix)]
fn check_key_unix_safety(
    ctx: &Ctx,
    path: &Path,
    meta: &std::fs::Metadata,
    warned_permissive: &AtomicBool,
) -> Fallible {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    #[cfg(target_os = "linux")]
    if let Ok(self_meta) = std::fs::metadata("/proc/self") {
        let uid = meta.uid();
        if uid != self_meta.uid() && uid != 0 {
            return Err(key_err("private key file is owned by another local user"));
        }
    }
    let mode = meta.permissions().mode();
    let parent_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent_writable =
        std::fs::metadata(parent_dir).is_ok_and(|m| m.permissions().mode() & 0o022 != 0);
    if (mode & 0o077 != 0 || parent_writable) && !warned_permissive.swap(true, Ordering::Relaxed) {
        let path_str = path.display().to_string();
        let mode_str = format!("{:04o}", mode & 0o7777);
        ctx.log_security(
            &log_events::KEY_FILE_PERMISSIVE,
            &[
                ("path", &path_str as &dyn LogValue),
                ("mode", &mode_str as &dyn LogValue),
            ],
        );
    }
    Ok(())
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "matches the Fallible signature of the unix implementation"
)]
fn check_key_unix_safety(
    _ctx: &Ctx,
    _path: &Path,
    _meta: &std::fs::Metadata,
    _warned_permissive: &AtomicBool,
) -> Fallible {
    Ok(())
}

#[cfg(unix)]
fn same_inode(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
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
