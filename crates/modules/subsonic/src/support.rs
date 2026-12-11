//! Shared handler helpers for `subsonic`.

use crate::config::Settings;
use crate::failures::SubsonicFailure;
use crate::live::LiveSearch;
use crate::remote;
use crate::token::TokenKey;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use timbre_edge_subsonic::convert::track_to_child;
use timbre_edge_subsonic::enrich::Enrichment;
use timbre_edge_subsonic::error;
use timbre_edge_subsonic::format::{respond, respond_error};
use timbre_edge_subsonic::model::Payload;
use timbre_edge_subsonic::model_media::ChildWire;
use timbre_kernel::catalog::{Catalog, Track};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::identity::UserName;
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT, PageRequest, Port};

/// Maximum concurrent cover-art operations accepted before fast-failing with 503
/// so thumbnail bursts cannot saturate the blocking thread pool.
const MAX_CONCURRENT_ART: usize = 8;

pub(crate) struct SubsonicModule {
    pub(crate) settings: OnceLock<Settings>,
    pub(crate) token_key: OnceLock<TokenKey>,
    pub(crate) live: LiveSearch,
    art_inflight: AtomicUsize,
}

impl Default for SubsonicModule {
    fn default() -> Self {
        Self {
            settings: OnceLock::new(),
            token_key: OnceLock::new(),
            live: LiveSearch::default(),
            art_inflight: AtomicUsize::new(0),
        }
    }
}

impl Port for SubsonicModule {}

pub(crate) struct ArtPermit(Arc<dyn SubsonicState>);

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

pub(crate) trait SubsonicState: Port {
    fn module(&self) -> &SubsonicModule;
}

impl SubsonicState for SubsonicModule {
    fn module(&self) -> &SubsonicModule {
        self
    }
}

pub(crate) fn state(ctx: &Ctx) -> Fallible<Arc<dyn SubsonicState>> {
    ctx.ports()
        .get::<dyn SubsonicState>()
        .ok_or_else(|| SubsonicFailure::NotConfigured.boxed())
}

pub(crate) fn settings(ctx: &Ctx) -> Settings {
    state(ctx)
        .ok()
        .and_then(|s| s.module().settings.get().copied())
        .unwrap_or_default()
}

pub(crate) fn actor(ctx: &Ctx) -> Option<UserName> {
    ctx.principal().map(|p| p.user().clone())
}

pub(crate) fn unavailable(ctx: &Ctx, req: &Request) -> Response {
    respond_error(ctx, req, error::GENERIC, error::NOT_AVAILABLE_MESSAGE)
}

pub(crate) fn missing(ctx: &Ctx, req: &Request, msg: &str) -> Response {
    respond_error(ctx, req, error::MISSING_PARAM, msg)
}

pub(crate) fn from_failure(
    ctx: &Ctx,
    req: &Request,
    failure: &dyn timbre_kernel::Failure,
) -> Response {
    let (code, msg) = error::from_failure(failure);
    respond_error(ctx, req, code, &msg)
}

/// Run blocking domain work and render its [`Payload`] or mapped Subsonic error.
pub(crate) fn blocking_payload<F>(ctx: Ctx, req: Request, work: F) -> BoxFuture<Fallible<Response>>
where
    F: FnOnce(&Ctx, &Request) -> Result<Payload, SubsonicError> + Send + 'static,
{
    Box::pin(async move {
        let ctx = remote::scoped(ctx);
        let work_ctx = ctx.clone();
        let (req, outcome) = ctx
            .blocking(move || {
                let res = work(&work_ctx, &req);
                (req, res)
            })
            .await?;
        let resp = match outcome {
            Ok(payload) => respond(&ctx, &req, payload),
            Err(SubsonicError::Wire { code, message }) => respond_error(&ctx, &req, code, &message),
            Err(SubsonicError::Domain(failure)) => from_failure(&ctx, &req, &*failure),
        };
        Ok(resp)
    })
}

/// Internal handler error unified into Subsonic wire responses.
pub(crate) enum SubsonicError {
    Wire { code: u16, message: String },
    Domain(Box<dyn timbre_kernel::Failure>),
}

impl SubsonicError {
    pub(crate) fn wire(code: u16, message: impl Into<String>) -> Self {
        Self::Wire {
            code,
            message: message.into(),
        }
    }

    pub(crate) fn unavailable() -> Self {
        Self::wire(error::GENERIC, error::NOT_AVAILABLE_MESSAGE)
    }

    pub(crate) fn missing(msg: &'static str) -> Self {
        Self::wire(error::MISSING_PARAM, msg)
    }

    pub(crate) fn forbidden() -> Self {
        Self::wire(
            error::FORBIDDEN,
            "User is not authorized for the given operation.",
        )
    }

    pub(crate) fn not_found() -> Self {
        Self::wire(error::NOT_FOUND, "Requested data was not found.")
    }
}

impl From<Box<dyn timbre_kernel::Failure>> for SubsonicError {
    fn from(failure: Box<dyn timbre_kernel::Failure>) -> Self {
        Self::Domain(failure)
    }
}

/// Hydrate ordered raw track ids (preserving duplicates, skipping vanished
/// tracks and, outside the federated scope, remote ids) and attach optional
/// `Activity` enrichment.
pub(crate) fn hydrate_tracks(
    ctx: &Ctx,
    catalog: &dyn Catalog,
    user: &UserName,
    ids: &[String],
) -> Result<Vec<ChildWire>, SubsonicError> {
    let map = hydrate_track_map(ctx, catalog, user, ids)?;
    Ok(ids.iter().filter_map(|id| map.get(id).cloned()).collect())
}

/// Hydrate a lookup map `raw_track_id -> ChildWire` for directory/queue/bookmark rendering.
pub(crate) fn hydrate_track_map(
    ctx: &Ctx,
    catalog: &dyn Catalog,
    user: &UserName,
    ids: &[String],
) -> Result<HashMap<String, ChildWire>, SubsonicError> {
    let (remote_ids, local_ids): (Vec<String>, Vec<String>) = ids
        .iter()
        .cloned()
        .partition(|id| remote::is_remote_raw(id));
    let tracks = load_raw_tracks(ctx, catalog, &local_ids)?;
    let mut id_refs: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
    let remote_refs: Vec<&str> = if remote::federated(ctx) {
        remote_ids.iter().map(String::as_str).collect()
    } else {
        Vec::new()
    };
    id_refs.extend(remote_refs.iter().copied());
    let enrich = Enrichment::for_tracks(ctx, user, &id_refs)?;
    let mut map = remote::stored_children(ctx, user, &remote_refs, &enrich)?;
    for track in &tracks {
        map.insert(track.id.clone(), track_to_child(track, &enrich));
    }
    Ok(map)
}

fn load_raw_tracks(
    ctx: &Ctx,
    catalog: &dyn Catalog,
    ids: &[String],
) -> Result<Vec<Track>, SubsonicError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut tracks: Vec<Track> = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(MAX_PAGE_LIMIT) {
        let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
        let page = catalog.tracks(
            ctx,
            &refs,
            PageRequest {
                limit: refs.len(),
                cursor: None,
            },
        )?;
        tracks.extend(page.items);
    }
    Ok(tracks)
}
