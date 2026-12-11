//! Strong-key auto-linking of local catalog tracks onto canonical entities.
//!
//! One ISRC or recording MBID that names exactly one local track and exactly
//! one of the user's entities becomes an automatic link. Anything ambiguous
//! (several local tracks, or several entities of the user sharing the key)
//! stays a `Suggested` link, which never plays. Every pass recomputes the
//! automatic links from scratch, so a changed tag or a removed file takes its
//! link away again; pinned and rejected tracks are left to the user.

use crate::config::shared_db;
use crate::log_events::LINKS_RECONCILED;
use crate::store::links::{
    self, LOCAL, LinkRow, OVERRIDE_PINNED, OVERRIDE_REJECTED, delete_local_link, local_links,
    put_link, touch_seq,
};
use crate::store::sql_err;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use timbre_edge_sqlite::rusqlite::{Connection, params};
use timbre_kernel::catalog::{Catalog, TrackKey, normalize_key};
use timbre_kernel::entity::{Delivery, EntityKind, LinkOrigin};
use timbre_kernel::identity::UserName;
use timbre_kernel::{Ctx, Fallible, MAX_PAGE_LIMIT, log};

struct KeyedEntity {
    user: String,
    canonical_id: String,
    isrc: Option<String>,
    mbid: Option<String>,
}

/// What one pass changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LinkStats {
    pub(crate) linked: u64,
    pub(crate) suggested: u64,
    pub(crate) unlinked: u64,
    pub(crate) entities: u64,
}

/// Recompute automatic local links for every user, or only for `user`.
pub(crate) fn reconcile(ctx: &Ctx, user: Option<&UserName>) -> Fallible<LinkStats> {
    let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
        return Ok(LinkStats::default());
    };
    let db = shared_db(ctx)?;
    let db = db.get(ctx)?;
    let rows = db.read(|sql| keyed_entities(sql, user.map(UserName::as_str)))?;
    // Catalog reads happen outside any entities transaction.
    let isrc_tracks = local_matches(ctx, catalog.as_ref(), TrackKey::Isrc, &rows, |r| {
        r.isrc.as_deref()
    })?;
    let mbid_tracks = local_matches(ctx, catalog.as_ref(), TrackKey::RecordingMbid, &rows, |r| {
        r.mbid.as_deref()
    })?;
    let wanted = desired_links(&rows, &isrc_tracks, &mbid_tracks);
    let stats = db.write(|tx| {
        let mut stats = LinkStats::default();
        for (row, desired) in rows.iter().zip(&wanted) {
            apply(tx, row, desired, &mut stats)?;
        }
        Ok(stats)
    })?;
    if stats.entities > 0 {
        log!(
            ctx,
            info,
            LINKS_RECONCILED,
            linked = stats.linked,
            suggested = stats.suggested,
            unlinked = stats.unlinked,
            entities = stats.entities
        );
    }
    Ok(stats)
}

fn keyed_entities(sql: &Connection, user: Option<&str>) -> Fallible<Vec<KeyedEntity>> {
    let mut stmt = sql
        .prepare(
            "SELECT user, canonical_id, isrc, mbid FROM entities_item
             WHERE kind = ?1 AND alias_to IS NULL AND (?2 IS NULL OR user = ?2)
             ORDER BY user, canonical_id",
        )
        .map_err(|e| sql_err(&e))?;
    let rows = stmt
        .query_map(params![EntityKind::Track.code(), user], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .map_err(|e| sql_err(&e))?;
    let mut out = Vec::new();
    for row in rows {
        let (user, canonical_id, isrc, mbid) = row.map_err(|e| sql_err(&e))?;
        out.push(KeyedEntity {
            user,
            canonical_id,
            isrc: isrc.and_then(|raw| normalize_key(TrackKey::Isrc, &raw)),
            mbid: mbid.and_then(|raw| normalize_key(TrackKey::RecordingMbid, &raw)),
        });
    }
    Ok(out)
}

fn local_matches(
    ctx: &Ctx,
    catalog: &dyn Catalog,
    key: TrackKey,
    rows: &[KeyedEntity],
    pick: impl Fn(&KeyedEntity) -> Option<&str>,
) -> Fallible<HashMap<String, BTreeSet<String>>> {
    let values: BTreeSet<&str> = rows.iter().filter_map(&pick).collect();
    let values: Vec<&str> = values.into_iter().collect();
    let mut out: HashMap<String, BTreeSet<String>> = HashMap::new();
    for chunk in values.chunks(MAX_PAGE_LIMIT) {
        for hit in catalog.tracks_by_key(ctx, key, chunk)? {
            out.entry(hit.value).or_default().insert(hit.track_id);
        }
    }
    Ok(out)
}

/// The automatic local links each row should carry, in row order.
fn desired_links(
    rows: &[KeyedEntity],
    isrc_tracks: &HashMap<String, BTreeSet<String>>,
    mbid_tracks: &HashMap<String, BTreeSet<String>>,
) -> Vec<BTreeMap<String, LinkOrigin>> {
    let mut shared: HashMap<(&str, TrackKey, &str), usize> = HashMap::new();
    for row in rows {
        if let Some(isrc) = row.isrc.as_deref() {
            *shared.entry((&row.user, TrackKey::Isrc, isrc)).or_default() += 1;
        }
        if let Some(mbid) = row.mbid.as_deref() {
            *shared
                .entry((&row.user, TrackKey::RecordingMbid, mbid))
                .or_default() += 1;
        }
    }
    rows.iter()
        .map(|row| {
            let mut found: BTreeMap<String, LinkOrigin> = BTreeMap::new();
            let mut ambiguous = false;
            let keyed = [
                (
                    TrackKey::Isrc,
                    row.isrc.as_deref(),
                    isrc_tracks,
                    LinkOrigin::Isrc,
                ),
                (
                    TrackKey::RecordingMbid,
                    row.mbid.as_deref(),
                    mbid_tracks,
                    LinkOrigin::Mbid,
                ),
            ];
            for (key, value, index, origin) in keyed {
                let Some(value) = value else { continue };
                let Some(tracks) = index.get(value) else {
                    continue;
                };
                if shared
                    .get(&(row.user.as_str(), key, value))
                    .is_some_and(|n| *n > 1)
                {
                    ambiguous = true;
                }
                for track in tracks {
                    found.entry(track.clone()).or_insert(origin);
                }
            }
            if ambiguous || found.len() > 1 {
                for origin in found.values_mut() {
                    *origin = LinkOrigin::Suggested;
                }
            }
            found
        })
        .collect()
}

fn apply(
    tx: &Connection,
    row: &KeyedEntity,
    desired: &BTreeMap<String, LinkOrigin>,
    stats: &mut LinkStats,
) -> Fallible {
    let user = row.user.as_str();
    let id = row.canonical_id.as_str();
    let existing = local_links(tx, user, id)?;
    let pinned = existing
        .iter()
        .any(|(_, origin)| *origin == LinkOrigin::User);
    let mut changed = false;
    for (native, origin) in &existing {
        let automatic = matches!(
            origin,
            LinkOrigin::Isrc | LinkOrigin::Mbid | LinkOrigin::Suggested
        );
        let keep = !pinned && desired.get(native) == Some(origin);
        if automatic && !keep {
            delete_local_link(tx, user, id, native)?;
            stats.unlinked = stats.unlinked.saturating_add(1);
            changed = true;
        }
    }
    if !pinned {
        for (native, origin) in desired {
            if existing.iter().any(|(n, o)| n == native && o == origin) {
                continue;
            }
            if matches!(
                links::override_state(tx, user, id, native)?,
                Some(OVERRIDE_REJECTED | OVERRIDE_PINNED)
            ) {
                continue;
            }
            put_link(
                tx,
                user,
                id,
                &LinkRow {
                    source: LOCAL,
                    native,
                    delivery: Delivery::Bytes,
                    origin: *origin,
                    quality_hint: None,
                },
            )?;
            if *origin == LinkOrigin::Suggested {
                stats.suggested = stats.suggested.saturating_add(1);
            } else {
                stats.linked = stats.linked.saturating_add(1);
            }
            changed = true;
        }
    }
    if changed {
        touch_seq(tx, user, id)?;
        stats.entities = stats.entities.saturating_add(1);
    }
    Ok(())
}
