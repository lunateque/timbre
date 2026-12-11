//! `getCoverArt` for remote provider artwork ids (`pa~<32-hex>`).

use crate::art::{ArtErr, ArtOutcome, read_image_body};
use timbre_edge_byteserve::if_none_match_etag;
use timbre_kernel::Ctx;
use timbre_kernel::entity::ArtId;
use timbre_kernel::providers::RemoteArtwork;

/// Remote covers change when the provider swaps them, so clients revalidate.
const REMOTE_CACHE: &[u8] = b"private, max-age=300, must-revalidate";

/// `None` when `raw_id` is not a remote artwork id.
pub(crate) fn parse(raw_id: &str) -> Option<ArtId> {
    match ArtId::parse(raw_id) {
        Ok(art @ ArtId::Remote(_)) => Some(art),
        _ => None,
    }
}

pub(crate) async fn load(
    ctx: &Ctx,
    art: &ArtId,
    size: Option<u32>,
    is_head: bool,
    inm_headers: &[(String, Vec<u8>)],
) -> Result<ArtOutcome, ArtErr> {
    let ArtId::Remote(hash) = art else {
        return Err(ArtErr::NotFound);
    };
    let remote = ctx
        .ports()
        .get::<dyn RemoteArtwork>()
        .ok_or(ArtErr::NotFound)?;
    let image = remote.image(ctx, hash, size).await?;
    let etag = format!("\"{}\"", image.etag);
    if if_none_match_etag(inm_headers, &image.etag) {
        return Ok(ArtOutcome::NotModified {
            etag,
            cache: REMOTE_CACHE,
        });
    }
    let (len, bytes) = read_image_body(image.body, is_head)?;
    Ok(ArtOutcome::Found {
        mime: image.mime,
        etag,
        cache: REMOTE_CACHE,
        len,
        bytes,
    })
}
