//! Symlink-safe, `0o700` disk storage and SQLite-indexed LRU eviction for
//! remote provider artwork (`pa~<32-hex>`).

use crate::config::shared_db;
use crate::failures::ProvidersFailure;
use crate::log_events;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use timbre_edge_sqlite::rusqlite::{OptionalExtension as _, params};
use timbre_kernel::artwork::{Image, ImageBody};
use timbre_kernel::entity::ArtHash;
use timbre_kernel::{Ctx, Fallible, log};

/// Hard cap on any decoded/cached remote artwork file read from disk (10 MiB).
pub(crate) const MAX_ART_DISK_BYTES: usize = 10 * 1024 * 1024;
/// Only update SQLite `last_used_ms` when older than 60s to avoid write chatter.
const TOUCH_INTERVAL_MS: i64 = 60_000;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Ensure the remote artwork cache directory exists with `0o700` permissions on
/// Unix and is neither a symlink nor a Windows reparse point.
pub(crate) fn ensure_cache_dir(dir: &Path) -> Fallible<PathBuf> {
    let created = match fs::create_dir_all(dir) {
        Ok(()) => true,
        Err(err) => return Err(io_err(dir, &err)),
    };
    let meta = fs::symlink_metadata(dir).map_err(|e| io_err(dir, &e))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() || is_reparse_point(&meta) {
        return Err(ProvidersFailure::VaultIo(format!(
            "invalid remote_art dir: {}",
            dir.display()
        ))
        .boxed());
    }
    #[cfg(unix)]
    if created {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = created;
    Ok(dir.to_path_buf())
}

/// Look up a cached remote artwork variant `(hash, size_key)` (`0` = original)
/// in SQLite and read its verified bytes from disk.
pub(crate) fn read_cached(
    ctx: &Ctx,
    dir: &Path,
    hash: &ArtHash,
    size_key: u32,
) -> Fallible<Option<Image>> {
    let key = cache_key(hash, size_key);
    let shared = shared_db(ctx)?;
    let db = shared.get(ctx)?;
    let row: Option<(String, String, String, i64)> = db.read(|sql| {
        sql.query_row(
            "SELECT file_name, mime, etag, last_used_ms FROM providers_art_cache WHERE cache_key = ?1",
            [&key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|e| sql_err(&e))
    })?;
    let Some((file_name, mime, etag, last_used_ms)) = row else {
        return Ok(None);
    };
    if !is_safe_file_name(&file_name) {
        let _ = delete_row(ctx, &key);
        return Ok(None);
    }
    let path = dir.join(&file_name);
    let Some(bytes) = read_regular_file(&path)? else {
        let _ = delete_row(ctx, &key);
        return Ok(None);
    };
    let now = now_ms();
    if now.saturating_sub(last_used_ms) >= TOUCH_INTERVAL_MS {
        let _ = db.write(|tx| {
            tx.execute(
                "UPDATE providers_art_cache SET last_used_ms = ?1 WHERE cache_key = ?2",
                params![now, &key],
            )
            .map_err(|e| sql_err(&e))?;
            Ok(())
        });
    }
    Ok(Some(Image {
        body: ImageBody::Bytes(bytes),
        mime,
        etag,
    }))
}

/// Atomically persist one encoded artwork file to disk and enforce `cap_bytes`
/// via SQLite-indexed LRU eviction.
#[expect(
    clippy::too_many_arguments,
    reason = "all parameters directly describe one cache entry write"
)]
pub(crate) fn store_cached(
    ctx: &Ctx,
    dir: &Path,
    cap_bytes: u64,
    hash: &ArtHash,
    size_key: u32,
    mime: &str,
    etag: &str,
    bytes: &[u8],
) -> Fallible {
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if cap_bytes == 0 || len > cap_bytes {
        return Ok(());
    }
    let dir = ensure_cache_dir(dir)?;
    let file_name = format!("{}-{size_key}.jpg", hash.as_str());
    let path = dir.join(&file_name);
    write_atomic(&dir, &path, bytes)?;

    let key = cache_key(hash, size_key);
    let now = now_ms();
    let len_i64 = i64::try_from(len).unwrap_or(i64::MAX);
    let size_i64 = i64::from(size_key);

    let shared = shared_db(ctx)?;
    let db = shared.get(ctx)?;
    let victims = db.write(|tx| {
        tx.execute(
            "INSERT INTO providers_art_cache (cache_key, hash, size, file_name, mime, etag, bytes, last_used_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(cache_key) DO UPDATE SET
                file_name = excluded.file_name,
                mime = excluded.mime,
                etag = excluded.etag,
                bytes = excluded.bytes,
                last_used_ms = excluded.last_used_ms",
            params![&key, hash.as_str(), size_i64, &file_name, mime, etag, len_i64, now],
        )
        .map_err(|e| sql_err(&e))?;

        let total_i64: i64 = tx
            .query_row(
                "SELECT COALESCE(SUM(bytes), 0) FROM providers_art_cache",
                [],
                |r| r.get(0),
            )
            .map_err(|e| sql_err(&e))?;
        let mut total = u64::try_from(total_i64).unwrap_or(0);
        if total <= cap_bytes {
            return Ok(Vec::new());
        }

        let mut stmt = tx
            .prepare(
                "SELECT cache_key, file_name, bytes FROM providers_art_cache
                 WHERE cache_key != ?1
                 ORDER BY last_used_ms ASC",
            )
            .map_err(|e| sql_err(&e))?;
        let rows = stmt
            .query_map([&key], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| sql_err(&e))?;
        let mut to_evict = Vec::new();
        for row in rows {
            if total <= cap_bytes {
                break;
            }
            let (ev_key, ev_file, ev_bytes_i64) = row.map_err(|e| sql_err(&e))?;
            let ev_bytes = u64::try_from(ev_bytes_i64).unwrap_or(0);
            total = total.saturating_sub(ev_bytes);
            to_evict.push((ev_key, ev_file));
        }
        drop(stmt);
        for (ev_key, _) in &to_evict {
            tx.execute(
                "DELETE FROM providers_art_cache WHERE cache_key = ?1",
                [ev_key],
            )
            .map_err(|e| sql_err(&e))?;
        }
        Ok(to_evict)
    })?;

    if !victims.is_empty() {
        let count = u64::try_from(victims.len()).unwrap_or(u64::MAX);
        for (_, ev_file) in victims {
            if is_safe_file_name(&ev_file) {
                let _ = fs::remove_file(dir.join(ev_file));
            }
        }
        log!(ctx, debug, log_events::ART_EVICTED, count = count);
    }
    Ok(())
}

fn delete_row(ctx: &Ctx, key: &str) -> Fallible {
    let shared = shared_db(ctx)?;
    let db = shared.get(ctx)?;
    db.write(|tx| {
        tx.execute(
            "DELETE FROM providers_art_cache WHERE cache_key = ?1",
            [key],
        )
        .map_err(|e| sql_err(&e))?;
        Ok(())
    })
}

fn read_regular_file(path: &Path) -> Fallible<Option<Vec<u8>>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_err(path, &err)),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() || is_reparse_point(&meta) {
        return Ok(None);
    }
    let file = match OpenOptions::new().read(true).open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_err(path, &err)),
    };
    let opened = file.metadata().map_err(|e| io_err(path, &e))?;
    if !opened.file_type().is_file() || is_reparse_point(&opened) {
        return Ok(None);
    }
    let cap = u64::try_from(MAX_ART_DISK_BYTES).unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    file.take(cap.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| io_err(path, &e))?;
    if bytes.len() > MAX_ART_DISK_BYTES {
        return Ok(None);
    }
    Ok(Some(bytes))
}

fn write_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> Fallible {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".art-{}-{seq}.tmp", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp).map_err(|e| io_err(&tmp, &e))?;
    let res = file.write_all(bytes);
    drop(file);
    let res = res.and_then(|()| fs::rename(&tmp, target));
    if let Err(err) = res {
        let _ = fs::remove_file(&tmp);
        return Err(io_err(target, &err));
    }
    Ok(())
}

fn cache_key(hash: &ArtHash, size_key: u32) -> String {
    format!("{}:{size_key}", hash.as_str())
}

fn is_safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg"))
}

#[cfg(windows)]
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    (meta.file_attributes() & 0x0400) != 0
}

#[cfg(not(windows))]
const fn is_reparse_point(_meta: &fs::Metadata) -> bool {
    false
}

fn now_ms() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    i64::try_from(millis).unwrap_or(i64::MAX)
}

fn io_err(path: &Path, err: &std::io::Error) -> Box<dyn timbre_kernel::Failure> {
    ProvidersFailure::VaultIo(format!("{}: {err}", path.display())).boxed()
}

fn sql_err(err: &timbre_edge_sqlite::rusqlite::Error) -> Box<dyn timbre_kernel::Failure> {
    ProvidersFailure::Internal(format!("sqlite error: {err}")).boxed()
}
