//! The stream parameters a request is served with: each one the client sent,
//! else the one its device key carries, else `[subsonic]`, else none, which
//! serves the original file.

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
    let device = ctx.principal().and_then(|p| p.device().map(str::to_owned));
    let (Some(device), Some(directory)) = (device, ctx.ports().get::<dyn Directory>()) else {
        return StreamProfile::default();
    };
    let work = ctx.clone();
    let id = device.clone();
    let failure = match ctx.blocking(move || directory.device(&work, &id)).await {
        Ok(Ok(found)) => return found.map_or_else(StreamProfile::default, |d| d.stream),
        Ok(Err(failure)) | Err(failure) => failure,
    };
    // The request still plays, with the server default standing in for the
    // device's own profile.
    log!(
        ctx,
        warn,
        DEVICE_PROFILE_UNREADABLE,
        device = device.as_str(),
        code = failure.code().as_str(),
    );
    StreamProfile::default()
}
