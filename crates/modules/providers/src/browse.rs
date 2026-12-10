//! Ephemeral catalog search, batch fetch, and remote collection browsing.

use crate::failures::ProvidersFailure;
use crate::service::ProvidersCore;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use timbre_kernel::entity::{EntityRef, ProviderId};
use timbre_kernel::identity::UserName;
use timbre_kernel::page::{Page, PageRequest};
use timbre_kernel::providers::{ProviderItem, ProviderSearchPage};
use timbre_kernel::{Ctx, Cursor, Fallible};

/// Unary RPC timeout for search, fetch, and collection browsing.
pub(crate) const BROWSE_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) async fn search(
    core: &Arc<ProvidersCore>,
    ctx: &Ctx,
    user: &UserName,
    provider: &ProviderId,
    query: &str,
    limit: usize,
    offset: usize,
) -> Fallible<ProviderSearchPage> {
    let client = core.supervisor.client(provider)?;
    let account = core.require_account_if_needed(ctx, user, provider).await?;
    let mut resp = client
        .search(provider, account, query, limit, offset, BROWSE_TIMEOUT)
        .await?;
    for item in &mut resp.items {
        core.art.stamp_ephemeral(provider, item);
        if let Some(cache) = core.snapshots() {
            cache.put(user, item.clone());
        }
    }
    let next = resp
        .has_more
        .then(|| Cursor::new(offset.saturating_add(resp.items.len()).to_string()));
    Ok(ProviderSearchPage {
        items: Page {
            items: resp.items,
            next,
        },
        degraded: resp.degraded,
    })
}

pub(crate) async fn fetch(
    core: &Arc<ProvidersCore>,
    ctx: &Ctx,
    user: &UserName,
    refs: Vec<EntityRef>,
) -> Fallible<Vec<ProviderItem>> {
    let mut grouped: BTreeMap<ProviderId, Vec<EntityRef>> = BTreeMap::new();
    for r in refs {
        let Some(provider) = r.source.provider() else {
            return Err(ProvidersFailure::BadRequest(
                "Cannot fetch a local entity from remote providers.",
            )
            .boxed());
        };
        grouped.entry(provider.clone()).or_default().push(r);
    }
    let mut out = Vec::new();
    for (provider, batch) in grouped {
        let client = core.supervisor.client(&provider)?;
        let account = core.require_account_if_needed(ctx, user, &provider).await?;
        let mut items = client
            .fetch(&provider, account, &batch, BROWSE_TIMEOUT)
            .await?;
        for item in &mut items {
            core.art.stamp_ephemeral(&provider, item);
            if let Some(cache) = core.snapshots() {
                cache.put(user, item.clone());
            }
        }
        // Persist `providers_remote_art` before returning so `entities` commits
        // never point to an art hash missing from durable storage.
        let persist_items = items.clone();
        let ctx_p = ctx.clone();
        ctx.blocking(move || {
            for item in &persist_items {
                crate::art::RemoteArt::persist_mapping(&ctx_p, item)?;
            }
            Ok::<(), Box<dyn timbre_kernel::Failure>>(())
        })
        .await??;
        out.extend(items);
    }
    Ok(out)
}

pub(crate) async fn collections(
    core: &Arc<ProvidersCore>,
    ctx: &Ctx,
    user: &UserName,
    provider: &ProviderId,
    limit: usize,
    offset: usize,
) -> Fallible<Page<ProviderItem>> {
    let client = core.supervisor.client(provider)?;
    let account = core.require_account_if_needed(ctx, user, provider).await?;
    let mut resp = client
        .collections(provider, account, limit, offset, BROWSE_TIMEOUT)
        .await?;
    for item in &mut resp.items {
        core.art.stamp_ephemeral(provider, item);
        if let Some(cache) = core.snapshots() {
            cache.put(user, item.clone());
        }
    }
    let next = resp
        .has_more
        .then(|| Cursor::new(offset.saturating_add(resp.items.len()).to_string()));
    Ok(Page {
        items: resp.items,
        next,
    })
}

pub(crate) async fn collection_items(
    core: &Arc<ProvidersCore>,
    ctx: &Ctx,
    user: &UserName,
    collection: EntityRef,
    limit: usize,
    offset: usize,
) -> Fallible<Page<ProviderItem>> {
    let Some(provider) = collection.source.provider().cloned() else {
        return Err(ProvidersFailure::BadRequest(
            "Collection reference must target a remote provider.",
        )
        .boxed());
    };
    let client = core.supervisor.client(&provider)?;
    let account = core.require_account_if_needed(ctx, user, &provider).await?;
    let mut resp = client
        .collection_items(
            &provider,
            account,
            &collection,
            limit,
            offset,
            BROWSE_TIMEOUT,
        )
        .await?;
    for item in &mut resp.items {
        core.art.stamp_ephemeral(&provider, item);
        if let Some(cache) = core.snapshots() {
            cache.put(user, item.clone());
        }
    }
    let next = resp
        .has_more
        .then(|| Cursor::new(offset.saturating_add(resp.items.len()).to_string()));
    Ok(Page {
        items: resp.items,
        next,
    })
}

pub(crate) fn parse_offset(page: PageRequest<'_>) -> (usize, usize) {
    let offset = page
        .cursor
        .and_then(|c| c.as_str().parse::<usize>().ok())
        .unwrap_or(0);
    (page.limit, offset)
}
