//! Effective delivery for remote ids: a local file linked onto the canonical
//! entity outranks every remote source, so it plays under the same id.

use crate::log_events::{LOCAL_LINK_FAILED, SOURCE_SUBSTITUTED};
use timbre_kernel::entities::Entities;
use timbre_kernel::{Ctx, Failure, log};

/// The local catalog track linked onto remote `track` for the caller, if any.
pub(crate) async fn linked_local(ctx: &Ctx, track: &str) -> Option<String> {
    let entities = ctx.ports().get::<dyn Entities>()?;
    let user = ctx.principal()?.user().clone();
    let work_ctx = ctx.clone();
    let id = track.to_owned();
    let looked_up = ctx
        .blocking(move || entities.local_source(&work_ctx, &user, &id))
        .await;
    match looked_up {
        Ok(Ok(found)) => found,
        Ok(Err(failure)) | Err(failure) => {
            log!(
                ctx,
                warn,
                LOCAL_LINK_FAILED,
                track = track,
                code = failure.code().as_str()
            );
            None
        }
    }
}

/// Record that `track` is served from `local`.
pub(crate) fn note_substitution(ctx: &Ctx, track: &str, local: &str) {
    log!(ctx, info, SOURCE_SUBSTITUTED, track = track, local = local);
}

/// A linked file that vanished since the last scan falls back to the remote
/// source; any other local failure is the answer.
pub(crate) fn falls_back(failure: &dyn Failure) -> bool {
    failure.status() == 404
}
