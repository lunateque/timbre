//! Row hydration, source-link loading, and two-strike availability transitions.

use crate::failures::EntitiesFailure;
use crate::store::{StoredEntity, next_seq, sql_err};
use timbre_edge_config::serde;
use timbre_edge_sqlite::json;
use timbre_edge_sqlite::rusqlite::{Connection, OptionalExtension as _, Row, params};
use timbre_kernel::Fallible;
use timbre_kernel::entity::{
    ArtistCreditRef, Delivery, Entity, EntityKind, EntitySnapshot, EntitySource, LinkOrigin,
    NativeId, ProviderId, SourceLinkInfo, Unavailability,
};

/// Minimum elapsed time between two definitive missing checks before marking `NotFound`.
pub(crate) const TWO_STRIKE_WINDOW_MS: i64 = 86_400_000;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(crate = "timbre_edge_config::serde")]
pub(crate) struct StoredArtist {
    pub(crate) id: String,
    pub(crate) name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) role: Option<String>,
}

/// Raw SQLite columns read from `entities_item`.
pub(crate) struct RawItemRow {
    pub(crate) canonical_id: String,
    kind_code: i64,
    seq: i64,
    rev: i64,
    title: String,
    artists_json: String,
    album_ref: Option<String>,
    album_name: Option<String>,
    duration_ms: Option<i64>,
    isrc: Option<String>,
    art_id: Option<String>,
    explicit: Option<i64>,
    track_number: Option<i64>,
    disc_number: Option<i64>,
    year: Option<i64>,
    region: Option<String>,
    playable_formats_json: String,
    provider_liked: Option<i64>,
    unavailable_code: Option<i64>,
    meta_json: Option<String>,
    archivable: i64,
    /// Canonical id this row was merged into, when it is an alias.
    pub(crate) alias_to: Option<String>,
}

impl RawItemRow {
    pub(crate) const fn seq(&self) -> i64 {
        self.seq
    }
}

pub(crate) fn map_item_row(r: &Row<'_>) -> timbre_edge_sqlite::rusqlite::Result<RawItemRow> {
    Ok(RawItemRow {
        canonical_id: r.get(0)?,
        kind_code: r.get(1)?,
        seq: r.get(2)?,
        rev: r.get(3)?,
        title: r.get(4)?,
        artists_json: r.get(5)?,
        album_ref: r.get(6)?,
        album_name: r.get(7)?,
        duration_ms: r.get(8)?,
        isrc: r.get(9)?,
        art_id: r.get(10)?,
        explicit: r.get(11)?,
        track_number: r.get(12)?,
        disc_number: r.get(13)?,
        year: r.get(14)?,
        region: r.get(15)?,
        playable_formats_json: r.get(16)?,
        provider_liked: r.get(17)?,
        unavailable_code: r.get(18)?,
        meta_json: r.get(19)?,
        archivable: r.get(20)?,
        alias_to: r.get(21)?,
    })
}

pub(crate) fn hydrate(raw: RawItemRow, sources: Vec<SourceLinkInfo>) -> Fallible<StoredEntity> {
    let kind = EntityKind::from_code(raw.kind_code).ok_or_else(|| {
        EntitiesFailure::Internal("invalid stored entity kind".to_owned()).boxed()
    })?;
    let artists: Vec<StoredArtist> = json::decode(&raw.artists_json)?;
    let playable_formats: Vec<String> = json::decode(&raw.playable_formats_json)?;
    let snapshot = EntitySnapshot {
        title: raw.title,
        artists: artists
            .into_iter()
            .map(|a| ArtistCreditRef {
                id: a.id,
                name: a.name,
                role: a.role,
            })
            .collect(),
        album_ref: raw.album_ref,
        album_name: raw.album_name,
        duration_ms: raw.duration_ms.and_then(|v| u64::try_from(v).ok()),
        isrc: raw.isrc,
        art_id: raw.art_id,
        explicit: raw.explicit.map(|v| v != 0),
        track_number: raw.track_number.and_then(|v| u32::try_from(v).ok()),
        disc_number: raw.disc_number.and_then(|v| u32::try_from(v).ok()),
        year: raw.year.and_then(|v| u32::try_from(v).ok()),
        region: raw.region,
        playable_formats,
        provider_liked: raw.provider_liked.map(|v| v != 0),
        meta: super::meta::decode(raw.meta_json.as_deref())?,
        archivable: raw.archivable != 0,
        rev: u64::try_from(raw.rev).unwrap_or(1),
    };
    Ok(StoredEntity {
        entity: Entity {
            canonical_id: raw.canonical_id,
            kind,
            snapshot,
            sources,
            seq: u64::try_from(raw.seq).unwrap_or(0),
        },
        persisted_unavailable: raw.unavailable_code.and_then(Unavailability::from_code),
    })
}

/// Load source links for one `(user, canonical_id)`, including the links of
/// every entity aliased into it; dropping an alias drops them again.
pub(crate) fn load_links(
    sql: &Connection,
    user: &str,
    canonical_id: &str,
) -> Fallible<Vec<SourceLinkInfo>> {
    let mut stmt = sql
        .prepare_cached(
            "SELECT source, native, delivery, origin, confidence, quality_hint
             FROM entities_source_link
             WHERE user = ?1 AND (canonical_id = ?2 OR canonical_id IN (
                 SELECT canonical_id FROM entities_item WHERE user = ?1 AND alias_to = ?2))
             ORDER BY origin, source, native",
        )
        .map_err(|e| sql_err(&e))?;
    let rows = stmt
        .query_map(params![user, canonical_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })
        .map_err(|e| sql_err(&e))?;
    let mut out = Vec::new();
    for row in rows {
        let (src_raw, native_raw, del_code, orig_code, conf_i64, quality_hint) =
            row.map_err(|e| sql_err(&e))?;
        let source = if src_raw == "local" {
            EntitySource::Local
        } else {
            let Ok(provider) = ProviderId::parse(&src_raw) else {
                continue;
            };
            EntitySource::Remote(provider)
        };
        let native = if source.is_local() {
            let Ok(n) = NativeId::parse_local(&native_raw) else {
                continue;
            };
            n
        } else {
            let Ok(n) = NativeId::parse_remote(&native_raw) else {
                continue;
            };
            n
        };
        let Some(delivery) = Delivery::from_code(del_code) else {
            continue;
        };
        let Some(origin) = LinkOrigin::from_code(orig_code) else {
            continue;
        };
        let confidence = u8::try_from(conf_i64).unwrap_or(100);
        out.push(SourceLinkInfo {
            source,
            native,
            delivery,
            origin,
            confidence,
            quality_hint,
        });
    }
    Ok(out)
}

/// Record a two-strike upstream availability check at `now_ms`.
pub(crate) fn record_availability_at(
    tx: &Connection,
    user: &str,
    entity_id: &str,
    definitive_missing: bool,
    reason: Option<Unavailability>,
    now_ms: i64,
) -> Fallible {
    let row: Option<(Option<i64>, Option<i64>)> = tx
        .query_row(
            "SELECT first_missing_at_ms, unavailable_code FROM entities_item
             WHERE user = ?1 AND canonical_id = ?2",
            params![user, entity_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| sql_err(&e))?;
    let Some((first_missing, cur_unavail)) = row else {
        return Ok(());
    };
    if !definitive_missing {
        if first_missing.is_some() || cur_unavail.is_some() {
            let seq = next_seq(tx, user)?;
            let seq_i64 = i64::try_from(seq).unwrap_or(i64::MAX);
            tx.execute(
                "UPDATE entities_item
                 SET first_missing_at_ms = NULL, unavailable_code = NULL, seq = ?1
                 WHERE user = ?2 AND canonical_id = ?3",
                params![seq_i64, user, entity_id],
            )
            .map_err(|e| sql_err(&e))?;
        }
        return Ok(());
    }
    if reason == Some(Unavailability::GeoRestricted) {
        let code = Unavailability::GeoRestricted.code();
        if cur_unavail != Some(code) {
            let seq = next_seq(tx, user)?;
            let seq_i64 = i64::try_from(seq).unwrap_or(i64::MAX);
            tx.execute(
                "UPDATE entities_item SET unavailable_code = ?1, seq = ?2
                 WHERE user = ?3 AND canonical_id = ?4",
                params![code, seq_i64, user, entity_id],
            )
            .map_err(|e| sql_err(&e))?;
        }
        return Ok(());
    }
    match first_missing {
        None => {
            tx.execute(
                "UPDATE entities_item SET first_missing_at_ms = ?1
                 WHERE user = ?2 AND canonical_id = ?3",
                params![now_ms, user, entity_id],
            )
            .map_err(|e| sql_err(&e))?;
        }
        Some(first) if now_ms.saturating_sub(first) >= TWO_STRIKE_WINDOW_MS => {
            let code = reason.unwrap_or(Unavailability::NotFound).code();
            if cur_unavail != Some(code) {
                let seq = next_seq(tx, user)?;
                let seq_i64 = i64::try_from(seq).unwrap_or(i64::MAX);
                tx.execute(
                    "UPDATE entities_item SET unavailable_code = ?1, seq = ?2
                     WHERE user = ?3 AND canonical_id = ?4",
                    params![code, seq_i64, user, entity_id],
                )
                .map_err(|e| sql_err(&e))?;
            }
        }
        Some(_) => {}
    }
    Ok(())
}
