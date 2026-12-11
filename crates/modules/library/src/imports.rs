//! The import directory: archived files written there are indexed on request.

use crate::config::{Settings, shared_db};
use crate::failures::{LibraryFailure, SCAN_RUNNING};
use crate::log_events::IMPORTED;
use crate::scan::{self, Running};
use crate::store::path_to_bytes;
use crate::{LibraryState, settings};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use timbre_edge_sqlite::rusqlite::OptionalExtension as _;
use timbre_kernel::{Ctx, Fallible, log};

/// How long an import waits for a running scan before giving up.
const SCAN_WAIT: Duration = Duration::from_secs(60);

/// The canonical import directory, created on first use. It must lie inside a
/// configured root, or the scan would never see what is written there.
pub(crate) fn dir(ctx: &Ctx, settings: &Settings) -> Fallible<Option<PathBuf>> {
    let Some(configured) = settings.import_dir.as_ref() else {
        return Ok(None);
    };
    let roots = settings.canonical_roots(shared_db(ctx)?.path())?;
    std::fs::create_dir_all(configured).map_err(crate::failures::io)?;
    let canonical = configured.canonicalize().map_err(crate::failures::io)?;
    if !roots.iter().any(|root| canonical.starts_with(root)) {
        return Err(LibraryFailure::RootInvalid(format!(
            "import_dir {} is not inside a library root",
            configured.display()
        ))
        .boxed());
    }
    Ok(Some(canonical))
}

/// Run an incremental scan so `path` is indexed, then return its track id.
pub(crate) fn index(
    ctx: &Ctx,
    library: &Arc<dyn LibraryState>,
    path: &Path,
) -> Fallible<Option<String>> {
    let settings = Arc::clone(settings(library.as_ref())?);
    let Some(root) = dir(ctx, &settings)? else {
        return Err(LibraryFailure::InvalidInput("No import directory is configured.").boxed());
    };
    let canonical = path.canonicalize().map_err(crate::failures::io)?;
    if !canonical.starts_with(&root) || !canonical.is_file() {
        return Err(
            LibraryFailure::InvalidInput("The file is not in the import directory.").boxed(),
        );
    }
    let running = wait_for_scan(library)?;
    scan::run(ctx, &running, &settings, false, &AtomicBool::new(false))?;
    drop(running);
    let track: Option<i64> = shared_db(ctx)?.get(ctx)?.read(|sql| {
        sql.query_row(
            "SELECT id FROM library_tracks WHERE canonical=?1",
            [path_to_bytes(&canonical)],
            |row| row.get(0),
        )
        .optional()
        .map_err(timbre_edge_sqlite::failures::query_error)
    })?;
    log!(
        ctx,
        info,
        IMPORTED,
        path = canonical.to_string_lossy().as_ref(),
        indexed = track.is_some(),
        track = track.unwrap_or(0)
    );
    Ok(track.map(|id| id.to_string()))
}

fn wait_for_scan(library: &Arc<dyn LibraryState>) -> Fallible<Running> {
    let started = Instant::now();
    loop {
        match Running::begin(Arc::clone(library)) {
            Ok(running) => return Ok(running),
            Err(error) if error.code() == SCAN_RUNNING && started.elapsed() < SCAN_WAIT => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(error),
        }
    }
}
