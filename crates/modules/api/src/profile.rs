//! Effective streaming profile resolution: request overrides > calling
//! device's `StreamProfile` (verified owned by the caller) > `[api]` default.

use crate::log_events::DEVICE_PROFILE_UNREADABLE;
use crate::support::settings;
use timbre_kernel::directory::{Directory, StreamFormat, StreamProfile};
use timbre_kernel::{Ctx, log};

pub(crate) async fn effective(ctx: &Ctx, asked: StreamProfile) -> StreamProfile {
    let complete = asked.format == Some(StreamFormat::Raw)
        || (asked.max_bitrate_kbps.is_some() && asked.format.is_some());
    let device = if complete {
        StreamProfile::default()
    } else {
        of_device(ctx).await
    };
    asked.or(device.or(settings(ctx).default_stream))
}

async fn of_device(ctx: &Ctx) -> StreamProfile {
    let Some(principal) = ctx.principal() else {
        return StreamProfile::default();
    };
    let user = principal.user().clone();
    let (Some(device), Some(directory)) = (
        principal.device().map(str::to_owned),
        ctx.ports().get::<dyn Directory>(),
    ) else {
        return StreamProfile::default();
    };
    let work = ctx.clone();
    let id = device.clone();
    let outcome = ctx
        .blocking(move || {
            let owner = directory.owner_of_device(&work, &id)?;
            if owner.as_ref() != Some(&user) {
                return Ok(None);
            }
            directory.device(&work, &id)
        })
        .await;
    let failure = match outcome {
        Ok(Ok(found)) => return found.map_or_else(StreamProfile::default, |d| d.stream),
        Ok(Err(failure)) | Err(failure) => failure,
    };
    log!(
        ctx,
        warn,
        DEVICE_PROFILE_UNREADABLE,
        device = device.as_str(),
        code = failure.code().as_str()
    );
    StreamProfile::default()
}
