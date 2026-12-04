//! Shared handler state, error conversion, and blocking dispatch helpers.

use crate::config::Settings;
use crate::failures::ApiFailure;
use crate::log_events::REQUEST_FAILED;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use timbre_edge_api::envelope;
use timbre_edge_api::failures::WireError;
use timbre_kernel::http::{Request, Response};
use timbre_kernel::identity::UserName;
use timbre_kernel::text::clean_label;
use timbre_kernel::{BoxFuture, Ctx, Cursor, Failure, Fallible, Port, log};

/// Maximum concurrent cover-art operations before fast-failing with `503 api.busy`.
const MAX_CONCURRENT_ART: usize = 8;

/// Internal module state held via a private port.
#[derive(Default)]
pub(crate) struct ApiModule {
    pub(crate) settings: OnceLock<Settings>,
    art_inflight: AtomicUsize,
}

impl Port for ApiModule {}

pub(crate) trait ApiState: Port {
    fn module(&self) -> &ApiModule;
}

impl ApiState for ApiModule {
    fn module(&self) -> &ApiModule {
        self
    }
}

/// RAII concurrency permit for cover-art decoding/reading.
pub(crate) struct ArtPermit(Arc<dyn ApiState>);

impl Drop for ArtPermit {
    fn drop(&mut self) {
        self.0.module().art_inflight.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) fn try_acquire_art_permit(ctx: &Ctx) -> Option<ArtPermit> {
    let holder = state(ctx).ok()?;
    let counter = &holder.module().art_inflight;
    let mut current = counter.load(Ordering::Acquire);
    while current < MAX_CONCURRENT_ART {
        match counter.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(ArtPermit(holder)),
            Err(observed) => current = observed,
        }
    }
    None
}

pub(crate) fn state(ctx: &Ctx) -> Fallible<Arc<dyn ApiState>> {
    ctx.ports()
        .get::<dyn ApiState>()
        .ok_or_else(|| ApiFailure::NotConfigured.boxed())
}

pub(crate) fn settings(ctx: &Ctx) -> Settings {
    state(ctx)
        .ok()
        .and_then(|s| s.module().settings.get().copied())
        .unwrap_or_default()
}

pub(crate) fn actor(ctx: &Ctx) -> Result<UserName, ApiError> {
    ctx.principal().map(|p| p.user().clone()).ok_or_else(|| {
        ApiError::Wire(WireError::new(
            403,
            timbre_edge_api::failures::FORBIDDEN,
            "Authentication context is missing.",
        ))
    })
}

/// Sanitized client label from `X-Timbre-Client`, falling back to `"api"`.
pub(crate) fn client_label(req: &Request) -> String {
    req.header("x-timbre-client")
        .and_then(|raw| std::str::from_utf8(raw).ok())
        .and_then(|text| clean_label(text, 64))
        .unwrap_or("api")
        .to_owned()
}

/// Read a named route path parameter, failing with `400 api.invalid_param` if absent or empty.
pub(crate) fn path_param<'a>(req: &'a Request, name: &str) -> Result<&'a str, ApiError> {
    req.param_named(name)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| WireError::invalid_param("Required path parameter is missing.").into())
}

/// Offset continuation cursor accepted by kernel offset-paged ports.
pub(crate) fn cursor_for_offset(offset: usize) -> Option<Cursor> {
    (offset > 0).then(|| Cursor::new(offset.to_string()))
}

/// Convert any [`Failure`] to the `/api/v1` JSON error envelope and log
/// unexpected `5xx` failures (excluding deliberate `501`/`503` service states).
pub(crate) fn from_failure(ctx: &Ctx, failure: &dyn Failure) -> Response {
    let status = failure.status();
    if status >= 500 && status != 501 && status != 503 {
        log!(
            ctx,
            warn,
            REQUEST_FAILED,
            code = failure.code().as_str(),
            status = u64::from(status)
        );
    }
    envelope::from_failure(failure)
}

/// Unified handler error rendered into the `/api/v1` JSON error envelope.
pub(crate) enum ApiError {
    Wire(WireError),
    Module(ApiFailure),
    Domain(Box<dyn Failure>),
}

impl ApiError {
    pub(crate) fn unavailable(service: &'static str) -> Self {
        Self::Module(ApiFailure::Unavailable(service))
    }

    pub(crate) fn not_found(msg: &'static str) -> Self {
        Self::Module(ApiFailure::NotFound(msg))
    }

    pub(crate) fn invalid_param(msg: &'static str) -> Self {
        Self::Wire(WireError::invalid_param(msg))
    }

    pub(crate) fn into_response(self, ctx: &Ctx) -> Response {
        match self {
            Self::Wire(err) => from_failure(ctx, &err),
            Self::Module(err) => from_failure(ctx, &err),
            Self::Domain(err) => from_failure(ctx, &*err),
        }
    }
}

impl From<WireError> for ApiError {
    fn from(err: WireError) -> Self {
        Self::Wire(err)
    }
}

impl From<ApiFailure> for ApiError {
    fn from(err: ApiFailure) -> Self {
        Self::Module(err)
    }
}

impl From<Box<dyn Failure>> for ApiError {
    fn from(err: Box<dyn Failure>) -> Self {
        Self::Domain(err)
    }
}

/// Run blocking domain work and render its [`Response`] or JSON error envelope.
pub(crate) fn blocking_response<F>(ctx: Ctx, req: Request, work: F) -> BoxFuture<Fallible<Response>>
where
    F: FnOnce(&Ctx, &Request) -> Result<Response, ApiError> + Send + 'static,
{
    Box::pin(async move {
        let work_ctx = ctx.clone();
        match ctx.blocking(move || work(&work_ctx, &req)).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(err)) => Ok(err.into_response(&ctx)),
            Err(panic_failure) => Ok(from_failure(&ctx, &*panic_failure)),
        }
    })
}
