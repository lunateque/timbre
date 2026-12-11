//! Manual link overrides, explicit source links and aliases.

use crate::autolink;
use crate::config::shared_db;
use crate::failures::EntitiesFailure;
use crate::log_events::{ALIAS_CHANGED, LINK_OVERRIDDEN, SOURCE_LINKED};
use crate::service::now_ms;
use crate::store::links::{
    self, LOCAL, LinkRow, OVERRIDE_PINNED, OVERRIDE_REJECTED, canonical_of, delete_local_link,
    local_links, put_link, touch_seq, write_override,
};
use timbre_kernel::catalog::Catalog;
use timbre_kernel::entities::{LinkOverride, SourceLinkUpsert};
use timbre_kernel::entity::{Delivery, EntityKind, LinkOrigin, NativeId};
use timbre_kernel::identity::UserName;
use timbre_kernel::{Ctx, Fallible, log};

fn unknown_entity() -> Box<dyn timbre_kernel::Failure> {
    EntitiesFailure::NotFound("Entity not found.").boxed()
}

/// Apply a user's [`LinkOverride`] for one local track.
pub(crate) fn set_local_link(
    ctx: &Ctx,
    user: &UserName,
    canonical_id: &str,
    local_track: &str,
    action: LinkOverride,
) -> Fallible {
    let native = NativeId::parse_local(local_track)
        .map_err(|_| EntitiesFailure::InvalidInput("Invalid local track id.").boxed())?;
    if action == LinkOverride::Pin {
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(|| EntitiesFailure::CatalogUnavailable.boxed())?;
        catalog.track(ctx, native.as_str()).map_err(|failure| {
            if failure.status() == 404 {
                EntitiesFailure::NotFound("Local track not found.").boxed()
            } else {
                failure
            }
        })?;
    }
    let u = user.as_str();
    let now = now_ms();
    let target = shared_db(ctx)?.get(ctx)?.write(|tx| {
        let (target, kind) = canonical_of(tx, u, canonical_id)?.ok_or_else(unknown_entity)?;
        if kind != EntityKind::Track {
            return Err(EntitiesFailure::InvalidInput("Only tracks link to local files.").boxed());
        }
        let n = native.as_str();
        match action {
            LinkOverride::Pin => {
                write_override(tx, u, &target, n, Some(OVERRIDE_PINNED), now)?;
                let row = LinkRow {
                    source: LOCAL,
                    native: n,
                    delivery: Delivery::Bytes,
                    origin: LinkOrigin::User,
                    quality_hint: None,
                };
                put_link(tx, u, &target, &row)?;
            }
            LinkOverride::Reject => {
                write_override(tx, u, &target, n, Some(OVERRIDE_REJECTED), now)?;
                delete_local_link(tx, u, &target, n)?;
            }
            LinkOverride::Reset => {
                write_override(tx, u, &target, n, None, now)?;
                let manual = local_links(tx, u, &target)?
                    .into_iter()
                    .any(|(other, origin)| other == n && origin == LinkOrigin::User);
                if manual {
                    delete_local_link(tx, u, &target, n)?;
                }
            }
        }
        touch_seq(tx, u, &target)?;
        Ok(target)
    })?;
    log!(
        ctx,
        info,
        LINK_OVERRIDDEN,
        user = u,
        entity = target.as_str(),
        track = native.as_str(),
        action = match action {
            LinkOverride::Pin => "pin",
            LinkOverride::Reject => "reject",
            LinkOverride::Reset => "reset",
        }
    );
    if action == LinkOverride::Reset {
        autolink::reconcile(ctx, Some(user))?;
    }
    Ok(())
}

/// `Entities::upsert_source_link`.
pub(crate) fn upsert_source_link(ctx: &Ctx, link: &SourceLinkUpsert<'_>) -> Fallible {
    let u = link.user.as_str();
    let source = link.source.source.as_str();
    let native = link.source.native.as_str();
    let now = now_ms();
    let written = shared_db(ctx)?.get(ctx)?.write(|tx| {
        let (target, _) = canonical_of(tx, u, link.canonical_id)?.ok_or_else(unknown_entity)?;
        if link.source.is_local() {
            let state = links::override_state(tx, u, &target, native)?;
            if link.origin == LinkOrigin::User {
                write_override(tx, u, &target, native, Some(OVERRIDE_PINNED), now)?;
            } else if state == Some(OVERRIDE_REJECTED) {
                return Ok(None);
            }
        }
        let row = LinkRow {
            source,
            native,
            delivery: link.delivery,
            origin: link.origin,
            quality_hint: link.quality_hint,
        };
        put_link(tx, u, &target, &row)?;
        touch_seq(tx, u, &target)?;
        Ok(Some(target))
    })?;
    if let Some(target) = written {
        log!(
            ctx,
            info,
            SOURCE_LINKED,
            user = u,
            entity = target.as_str(),
            source = source,
            native = native,
            key = link.key_value
        );
    }
    Ok(())
}

/// `Entities::record_alias`.
pub(crate) fn record_alias(ctx: &Ctx, user: &UserName, from_id: &str, to_id: &str) -> Fallible {
    let u = user.as_str();
    let target = shared_db(ctx)?.get(ctx)?.write(|tx| {
        let (from_target, from_kind) = canonical_of(tx, u, from_id)?.ok_or_else(unknown_entity)?;
        let (to_target, to_kind) = canonical_of(tx, u, to_id)?.ok_or_else(unknown_entity)?;
        if from_target != from_id {
            return Err(EntitiesFailure::InvalidInput("The entity is already an alias.").boxed());
        }
        if to_target == from_id || from_kind != to_kind {
            return Err(EntitiesFailure::InvalidInput(
                "An alias must join two different entities of one kind.",
            )
            .boxed());
        }
        links::set_alias(tx, u, from_id, &to_target)?;
        Ok(to_target)
    })?;
    log!(
        ctx,
        info,
        ALIAS_CHANGED,
        user = u,
        from = from_id,
        to = target.as_str(),
        removed = false
    );
    Ok(())
}

/// `Entities::remove_alias`.
pub(crate) fn remove_alias(ctx: &Ctx, user: &UserName, from_id: &str) -> Fallible {
    let u = user.as_str();
    let target = shared_db(ctx)?
        .get(ctx)?
        .write(|tx| links::clear_alias(tx, u, from_id))?
        .ok_or_else(|| EntitiesFailure::InvalidInput("The entity is not an alias.").boxed())?;
    log!(
        ctx,
        info,
        ALIAS_CHANGED,
        user = u,
        from = from_id,
        to = target.as_str(),
        removed = true
    );
    Ok(())
}

/// `Entities::local_source`.
pub(crate) fn local_source(
    ctx: &Ctx,
    user: &UserName,
    canonical_id: &str,
) -> Fallible<Option<String>> {
    let u = user.as_str();
    shared_db(ctx)?.get(ctx)?.read(|sql| {
        let Some((target, _)) = canonical_of(sql, u, canonical_id)? else {
            return Ok(None);
        };
        links::winning_local(sql, u, &target)
    })
}
