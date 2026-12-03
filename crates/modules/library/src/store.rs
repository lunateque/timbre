use crate::failures::LibraryFailure;
use std::path::{Path, PathBuf};
use timbre_edge_sqlite::failures::query_error;
use timbre_edge_sqlite::rusqlite::{Connection, OptionalExtension as _, Params, Row};
use timbre_kernel::Fallible;

pub(crate) fn one<T>(
    sql: &Connection,
    query: &str,
    values: impl Params,
    map: impl FnOnce(&Row<'_>) -> timbre_edge_sqlite::rusqlite::Result<T>,
) -> Fallible<T> {
    sql.prepare_cached(query)
        .map_err(query_error)?
        .query_row(values, map)
        .optional()
        .map_err(query_error)?
        .ok_or_else(|| LibraryFailure::NotFound.boxed())
}

pub(crate) fn all<T>(
    sql: &Connection,
    query: &str,
    values: impl Params,
    map: impl FnMut(&Row<'_>) -> timbre_edge_sqlite::rusqlite::Result<T>,
) -> Fallible<Vec<T>> {
    sql.prepare_cached(query)
        .map_err(query_error)?
        .query_map(values, map)
        .map_err(query_error)?
        .collect::<Result<_, _>>()
        .map_err(query_error)
}

pub(crate) fn exec(sql: &Connection, query: &str, values: impl Params) -> Fallible<usize> {
    sql.prepare_cached(query)
        .map_err(query_error)?
        .execute(values)
        .map_err(query_error)
}

pub(crate) fn diagnose(sql: &Connection, track: i64, kind: &str, detail: &str) -> Fallible {
    exec(
        sql,
        "INSERT OR REPLACE INTO library_diagnostics(track_id,kind,detail) VALUES(?1,?2,?3)",
        timbre_edge_sqlite::rusqlite::params![track, kind, detail],
    )?;
    Ok(())
}

pub(crate) fn id(value: &str) -> Fallible<i64> {
    let parsed: i64 = value
        .parse()
        .map_err(|_| LibraryFailure::NotFound.boxed())?;
    if parsed <= 0 || parsed.to_string() != value {
        return Err(LibraryFailure::NotFound.boxed());
    }
    Ok(parsed)
}

pub(crate) fn integer(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

pub(crate) fn unsigned(row: &Row<'_>, index: usize) -> timbre_edge_sqlite::rusqlite::Result<u64> {
    let value: i64 = row.get(index)?;
    u64::try_from(value)
        .map_err(|_| timbre_edge_sqlite::rusqlite::Error::IntegralValueOutOfRange(index, value))
}

#[cfg(unix)]
pub(crate) fn path_to_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(unix)]
fn bytes_to_path(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    Path::new(std::ffi::OsStr::from_bytes(bytes)).to_path_buf()
}

#[cfg(windows)]
pub(crate) fn path_to_bytes(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(windows)]
fn bytes_to_path(bytes: &[u8]) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    let units: Vec<_> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect();
    std::ffi::OsString::from_wide(&units).into()
}

pub(crate) fn row_path(
    row: &Row<'_>,
    column: usize,
) -> timbre_edge_sqlite::rusqlite::Result<PathBuf> {
    row.get_ref(column)?
        .as_blob()
        .map(bytes_to_path)
        .map_err(|error| {
            timbre_edge_sqlite::rusqlite::Error::FromSqlConversionFailure(
                column,
                timbre_edge_sqlite::rusqlite::types::Type::Blob,
                Box::new(error),
            )
        })
}

pub(crate) fn optional_path(
    row: &Row<'_>,
    column: usize,
) -> timbre_edge_sqlite::rusqlite::Result<Option<PathBuf>> {
    use timbre_edge_sqlite::rusqlite::types::ValueRef;
    if row.get_ref(column)? == ValueRef::Null {
        Ok(None)
    } else {
        row_path(row, column).map(Some)
    }
}

pub(crate) fn active_roots(
    settings: Option<&std::sync::Arc<crate::config::Settings>>,
) -> Vec<PathBuf> {
    let Some(settings) = settings else {
        return Vec::new();
    };
    settings
        .roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .collect()
}

pub(crate) fn contained(path: &Path, root: &Path) -> Fallible<PathBuf> {
    path.canonicalize()
        .ok()
        .filter(|candidate| candidate.starts_with(root) && candidate.is_file())
        .ok_or_else(|| LibraryFailure::NotFound.boxed())
}

/// Open `path` only if it stays a regular file contained under `root`.
///
/// On Linux, opens with `O_NONBLOCK` and `O_NOFOLLOW` (preventing FIFO hangs
/// and leaf symlink swaps), checks `fstat` is a regular file, and verifies the
/// kernel's `/proc/self/fd/<fd>` resolved path stays under `root` and matches
/// the descriptor's `(dev, ino)`. Other Unix platforms fall back to post-open
/// re-canonicalization and `(dev, ino)` verification. Windows opens with
/// `FILE_FLAG_OPEN_REPARSE_POINT` and rejects reparse points and non-files.
pub(crate) fn open_contained(path: &Path, root: &Path) -> Fallible<(std::fs::File, PathBuf, u64)> {
    let first = contained(path, root)?;
    let file = open_regular_flags(&first)?;
    let meta = file
        .metadata()
        .map_err(|_| LibraryFailure::NotFound.boxed())?;
    if !meta.is_file() {
        return Err(LibraryFailure::NotFound.boxed());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(LibraryFailure::NotFound.boxed());
        }
        Ok((file, first, meta.len()))
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd as _;
        use std::os::unix::fs::MetadataExt as _;
        let fd_link = format!("/proc/self/fd/{}", file.as_raw_fd());
        let resolved =
            std::fs::read_link(&fd_link).map_err(|_| LibraryFailure::NotFound.boxed())?;
        if !resolved.starts_with(root) {
            return Err(LibraryFailure::NotFound.boxed());
        }
        let link_meta =
            std::fs::symlink_metadata(&resolved).map_err(|_| LibraryFailure::NotFound.boxed())?;
        if !link_meta.is_file() || link_meta.dev() != meta.dev() || link_meta.ino() != meta.ino() {
            return Err(LibraryFailure::NotFound.boxed());
        }
        Ok((file, resolved, meta.len()))
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        use std::os::unix::fs::MetadataExt as _;
        let recheck = contained(path, root)?;
        let recheck_meta =
            std::fs::symlink_metadata(&recheck).map_err(|_| LibraryFailure::NotFound.boxed())?;
        if !recheck_meta.is_file()
            || recheck_meta.dev() != meta.dev()
            || recheck_meta.ino() != meta.ino()
        {
            return Err(LibraryFailure::NotFound.boxed());
        }
        Ok((file, recheck, meta.len()))
    }
}

fn open_regular_flags(path: &Path) -> Fallible<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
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
    opts.open(path)
        .map_err(|_| LibraryFailure::NotFound.boxed())
}
