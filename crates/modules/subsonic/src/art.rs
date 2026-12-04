//! Cover artwork endpoint (`getCoverArt`) with bounded size, `ETag` 304
//! validation, private-playlist authorization, and fast-fail concurrency cap.

use crate::failures::SubsonicFailure;
use crate::support::{actor, from_failure, missing, settings, try_acquire_art_permit, unavailable};
use std::io::Read as _;
use timbre_edge_subsonic::error;
use timbre_edge_subsonic::format::{respond_error, respond_error_status};
use timbre_edge_subsonic::ids::{self, EntityRef};
use timbre_edge_subsonic::params;
use timbre_kernel::artwork::{Artwork, ImageBody};
use timbre_kernel::catalog::Catalog;
use timbre_kernel::folders::{Folders, Versioned};
use timbre_kernel::http::{Body, Method, Request, Response};
use timbre_kernel::identity::UserName;
use timbre_kernel::library_tree::{FolderEntry, LibraryFile};
use timbre_kernel::playlists::Playlists;
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT, PageRequest};

/// Upper bound on artwork bytes read from a cached thumbnail file handle.
const MAX_ART_BYTES: u64 = 32 * 1024 * 1024;

pub(crate) fn get_cover_art(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(artwork) = ctx.ports().get::<dyn Artwork>() else {
            return Ok(unavailable(&ctx, &req));
        };
        let Some(raw_id) = params::required_str(&req, "id").map(str::to_owned) else {
            return Ok(missing(&ctx, &req, "Required parameter `id` is missing."));
        };
        let Ok(size) = params::opt_u32(&req, "size") else {
            return Ok(missing(&ctx, &req, "Invalid `size` parameter."));
        };
        if size == Some(0) {
            return Ok(missing(&ctx, &req, "Parameter `size` must be positive."));
        }
        // Ultrasonic asks 2400 for its full-screen player. Thumbnails never
        // upscale, so a clamped request costs what the cap itself does.
        let cap = settings(&ctx).max_cover_art_size;
        let size = size.map(|s| s.min(cap));
        let Some(permit) = try_acquire_art_permit(&ctx) else {
            return Ok(respond_error_status(
                &ctx,
                &req,
                503,
                error::GENERIC,
                "Cover art service is temporarily busy.",
            ));
        };
        let user = actor(&ctx);
        let is_head = req.method == Method::Head;
        let inm = req.header("if-none-match").map(<[u8]>::to_vec);

        let work_ctx = ctx.clone();
        let outcome = ctx
            .blocking(move || {
                // Keep the permit attached to the blocking thread until decode finishes
                // so disconnecting clients cannot bypass the concurrency cap.
                let _permit = permit;
                load_art(
                    &work_ctx,
                    artwork.as_ref(),
                    user.as_ref(),
                    &raw_id,
                    size,
                    is_head,
                    inm.as_deref(),
                )
            })
            .await?;

        Ok(render_art_outcome(&ctx, &req, is_head, outcome))
    })
}

fn load_art(
    ctx: &Ctx,
    artwork: &dyn Artwork,
    user: Option<&UserName>,
    raw_id: &str,
    size: Option<u32>,
    is_head: bool,
    inm: Option<&[u8]>,
) -> Result<ArtOutcome, ArtErr> {
    let art_id = resolve_art_id(ctx, user, raw_id)?;
    let image = artwork.image(ctx, &art_id, size)?;
    let etag = format!("\"{}\"", image.etag);
    if inm.is_some_and(|hdr| etag_matches(hdr, &image.etag)) {
        return Ok(ArtOutcome::NotModified { etag });
    }
    let (len, bytes) = read_image_body(image.body, is_head)?;
    Ok(ArtOutcome::Found {
        mime: image.mime,
        etag,
        len,
        bytes,
    })
}

fn read_image_body(body: ImageBody, is_head: bool) -> Result<(u64, Vec<u8>), ArtErr> {
    match body {
        ImageBody::Bytes(data) => {
            let len = u64::try_from(data.len()).unwrap_or(u64::MAX);
            Ok((len, if is_head { Vec::new() } else { data }))
        }
        ImageBody::CacheFile(mut file) => {
            let meta_len = file.metadata().map_or(0, |m| m.len());
            if is_head {
                return Ok((meta_len, Vec::new()));
            }
            let mut data = Vec::new();
            (&mut file)
                .take(MAX_ART_BYTES.saturating_add(1))
                .read_to_end(&mut data)
                .map_err(|_| SubsonicFailure::MediaIo("Failed to read cached artwork.").boxed())?;
            if u64::try_from(data.len()).unwrap_or(u64::MAX) > MAX_ART_BYTES {
                return Err(SubsonicFailure::MediaIo("Artwork exceeds size cap.")
                    .boxed()
                    .into());
            }
            let len = u64::try_from(data.len()).unwrap_or(u64::MAX);
            Ok((len, data))
        }
    }
}

fn render_art_outcome(
    ctx: &Ctx,
    req: &Request,
    is_head: bool,
    outcome: Result<ArtOutcome, ArtErr>,
) -> Response {
    match outcome {
        Ok(ArtOutcome::NotModified { etag }) => Response::new(304)
            .with_header("etag", etag.as_bytes())
            .with_header("cache-control", b"private, max-age=86400")
            .with_header("x-content-type-options", b"nosniff"),
        Ok(ArtOutcome::Found {
            mime,
            etag,
            len,
            bytes,
        }) => {
            let len_text = len.to_string();
            let mut resp = Response::new(200)
                .with_header("content-type", mime.as_bytes())
                .with_header("etag", etag.as_bytes())
                .with_header("cache-control", b"private, max-age=86400")
                .with_header("x-content-type-options", b"nosniff");
            if is_head {
                resp = resp.with_header("content-length", len_text.as_bytes());
            } else {
                resp = resp.with_body(Body::Bytes(bytes));
            }
            resp
        }
        Err(ArtErr::NotFound) => {
            respond_error(ctx, req, error::NOT_FOUND, "Cover art was not found.")
        }
        Err(ArtErr::Failure(failure)) => from_failure(ctx, req, &*failure),
    }
}

enum ArtOutcome {
    NotModified {
        etag: String,
    },
    Found {
        mime: String,
        etag: String,
        len: u64,
        bytes: Vec<u8>,
    },
}

enum ArtErr {
    NotFound,
    Failure(Box<dyn timbre_kernel::Failure>),
}

impl From<Box<dyn timbre_kernel::Failure>> for ArtErr {
    fn from(f: Box<dyn timbre_kernel::Failure>) -> Self {
        Self::Failure(f)
    }
}

fn resolve_art_id(ctx: &Ctx, user: Option<&UserName>, raw_id: &str) -> Result<String, ArtErr> {
    if ids::is_art_id(raw_id) {
        return Ok(raw_id.to_owned());
    }
    if let Some(pl_id) = raw_id.strip_prefix("pl-") {
        let Some(actor) = user else {
            return Err(ArtErr::NotFound);
        };
        let Some(playlists) = ctx.ports().get::<dyn Playlists>() else {
            return Err(ArtErr::NotFound);
        };
        let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
            return Err(ArtErr::NotFound);
        };
        let detail = playlists
            .get(
                ctx,
                actor,
                pl_id,
                PageRequest {
                    limit: 1,
                    cursor: None,
                },
            )
            .map_err(|_| ArtErr::NotFound)?;
        let first = detail.entries.items.first().ok_or(ArtErr::NotFound)?;
        let track = catalog.track(ctx, first).map_err(|_| ArtErr::NotFound)?;
        return track.cover_art.ok_or(ArtErr::NotFound);
    }
    let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
        return Err(ArtErr::NotFound);
    };
    if let Some(folder_id) = ids::parse_folder(raw_id) {
        return folder_art(ctx, catalog.as_ref(), folder_id);
    }
    let page = PageRequest {
        limit: 1,
        cursor: None,
    };
    match ids::parse_entity(raw_id) {
        Some(EntityRef::Album(id)) => catalog
            .album(ctx, id, page)
            .ok()
            .and_then(|d| d.album.cover_art)
            .ok_or(ArtErr::NotFound),
        Some(EntityRef::Track(id)) => catalog
            .track(ctx, id)
            .ok()
            .and_then(|t| t.cover_art)
            .ok_or(ArtErr::NotFound),
        Some(EntityRef::Artist(id)) => catalog
            .artist(ctx, id, page)
            .ok()
            .and_then(|d| d.artist.cover_art)
            .ok_or(ArtErr::NotFound),
        None => Err(ArtErr::NotFound),
    }
}

/// A folder shows the art of its first audio file, as `getMusicDirectory`
/// children carry `coverArt=fd-<id>`; a folder of folders has none.
fn folder_art(ctx: &Ctx, catalog: &dyn Catalog, folder_id: &str) -> Result<String, ArtErr> {
    let folders = ctx.ports().get::<dyn Folders>().ok_or(ArtErr::NotFound)?;
    let page = PageRequest {
        limit: MAX_PAGE_LIMIT,
        cursor: None,
    };
    let Ok(Versioned::Changed { value: folder, .. }) = folders.folder(ctx, folder_id, None, page)
    else {
        return Err(ArtErr::NotFound);
    };
    let track_id = folder
        .children
        .items
        .iter()
        .find_map(|entry| match entry {
            FolderEntry::File {
                kind: LibraryFile::Audio { track_id },
                ..
            } => Some(track_id.as_str()),
            _ => None,
        })
        .ok_or(ArtErr::NotFound)?;
    catalog
        .track(ctx, track_id)
        .ok()
        .and_then(|t| t.cover_art)
        .ok_or(ArtErr::NotFound)
}

fn etag_matches(header: &[u8], raw_etag: &str) -> bool {
    let Ok(text) = std::str::from_utf8(header) else {
        return false;
    };
    for part in text.split(',') {
        let trimmed = part.trim();
        if trimmed == "*" {
            return true;
        }
        let unweak = trimmed.strip_prefix("W/").unwrap_or(trimmed);
        if let Some(inner) = unweak.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
            && inner == raw_etag
        {
            return true;
        }
    }
    false
}
