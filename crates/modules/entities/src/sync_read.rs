//! Keyset-paginated per-user bootstrap and delta sync (`Entities::sync_since`).

use crate::config::shared_db;
use crate::failures::EntitiesFailure;
use crate::store::{self, StoredEntity, sql_err};
use timbre_edge_sqlite::rusqlite::{Connection, params};
use timbre_kernel::entity::{AccountView, EntityChange, EntitySyncPage, effective_delivery};
use timbre_kernel::identity::UserName;
use timbre_kernel::page::Window;
use timbre_kernel::providers::Providers;
use timbre_kernel::{Ctx, Fallible, SyncCursor};

enum RawChange {
    Item(Box<StoredEntity>),
    Tombstone(String),
    Alias { from_id: String, to_id: String },
}

struct SelectedSync {
    latest_seq: u64,
    next_cursor: SyncCursor,
    has_more: bool,
    reset_required: bool,
    changes: Vec<(u64, RawChange)>,
}

fn check_args(cursor: SyncCursor, limit: usize) -> Fallible {
    if limit == 0 {
        return Err(EntitiesFailure::InvalidInput("Sync limit must be between 1 and 500.").boxed());
    }
    Window::check_limit(limit)?;
    if let SyncCursor::Bootstrap {
        after_seq,
        snapshot_seq,
    } = cursor
        && after_seq > snapshot_seq
    {
        return Err(EntitiesFailure::InvalidInput("Invalid sync cursor.").boxed());
    }
    Ok(())
}

fn collect_changes(
    sql: &Connection,
    user: &str,
    after: i64,
    ceiling: i64,
    fetch: i64,
    include_tombstones: bool,
) -> Fallible<Vec<(u64, RawChange)>> {
    let mut out = Vec::new();
    let mut stmt = sql
        .prepare_cached(&format!(
            "SELECT {} FROM entities_item
             WHERE user = ?1 AND seq > ?2 AND seq <= ?3
             ORDER BY seq ASC, canonical_id ASC
             LIMIT ?4",
            store::ITEM_COLUMNS
        ))
        .map_err(|e| sql_err(&e))?;
    let rows = stmt
        .query_map(params![user, after, ceiling, fetch], store::map_item_row)
        .map_err(|e| sql_err(&e))?;
    let mut raw_items = Vec::new();
    for row in rows {
        raw_items.push(row.map_err(|e| sql_err(&e))?);
    }
    drop(stmt);
    for raw in raw_items {
        if let Some(to_id) = raw.alias_to.clone() {
            let seq = u64::try_from(raw.seq()).unwrap_or(0);
            out.push((
                seq,
                RawChange::Alias {
                    from_id: raw.canonical_id,
                    to_id,
                },
            ));
            continue;
        }
        let links = store::load_links(sql, user, &raw.canonical_id)?;
        let hydrated = store::hydrate(raw, links)?;
        let seq = hydrated.entity.seq;
        out.push((seq, RawChange::Item(Box::new(hydrated))));
    }
    if include_tombstones {
        let mut tstmt = sql
            .prepare_cached(
                "SELECT seq, canonical_id FROM entities_tombstone
                 WHERE user = ?1 AND seq > ?2
                 ORDER BY seq ASC
                 LIMIT ?3",
            )
            .map_err(|e| sql_err(&e))?;
        let trows = tstmt
            .query_map(params![user, after, fetch], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| sql_err(&e))?;
        for trow in trows {
            let (seq_i64, id) = trow.map_err(|e| sql_err(&e))?;
            let seq = u64::try_from(seq_i64).unwrap_or(0);
            out.push((seq, RawChange::Tombstone(id)));
        }
    }
    Ok(out)
}

fn select_sync_page(
    sql: &Connection,
    user: &str,
    normalized: SyncCursor,
    limit: usize,
) -> Fallible<SelectedSync> {
    let (latest_seq, pruned) = store::user_seq_state(sql, user)?;
    let fetch = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
    match normalized {
        SyncCursor::Bootstrap {
            after_seq,
            snapshot_seq,
        } => {
            if snapshot_seq > 0 && (snapshot_seq < pruned || snapshot_seq > latest_seq) {
                return Ok(SelectedSync {
                    latest_seq,
                    next_cursor: SyncCursor::START,
                    has_more: false,
                    reset_required: true,
                    changes: Vec::new(),
                });
            }
            let anchor = if snapshot_seq == 0 {
                latest_seq
            } else {
                snapshot_seq
            };
            let after_i64 = i64::try_from(after_seq).unwrap_or(i64::MAX);
            let ceiling_i64 = i64::try_from(anchor).unwrap_or(i64::MAX);
            let mut changes = collect_changes(sql, user, after_i64, ceiling_i64, fetch, false)?;
            changes.sort_by_key(|(seq, _)| *seq);
            if changes.len() > limit {
                changes.truncate(limit);
                let last_seq = changes.last().map_or(after_seq, |(s, _)| *s);
                Ok(SelectedSync {
                    latest_seq,
                    next_cursor: SyncCursor::Bootstrap {
                        after_seq: last_seq,
                        snapshot_seq: anchor,
                    },
                    has_more: true,
                    reset_required: false,
                    changes,
                })
            } else {
                let next_cursor = if anchor == 0 {
                    SyncCursor::START
                } else {
                    SyncCursor::Delta(anchor)
                };
                Ok(SelectedSync {
                    latest_seq,
                    next_cursor,
                    has_more: latest_seq > anchor,
                    reset_required: false,
                    changes,
                })
            }
        }
        SyncCursor::Delta(since) => {
            if since < pruned || since > latest_seq {
                return Ok(SelectedSync {
                    latest_seq,
                    next_cursor: SyncCursor::START,
                    has_more: false,
                    reset_required: true,
                    changes: Vec::new(),
                });
            }
            let since_i64 = i64::try_from(since).unwrap_or(i64::MAX);
            let mut changes = collect_changes(sql, user, since_i64, i64::MAX, fetch, true)?;
            changes.sort_by_key(|(seq, _)| *seq);
            let has_more = changes.len() > limit;
            changes.truncate(limit);
            let next_cursor = if has_more {
                SyncCursor::Delta(changes.last().map_or(since, |(s, _)| *s))
            } else {
                SyncCursor::Delta(latest_seq)
            };
            Ok(SelectedSync {
                latest_seq,
                next_cursor,
                has_more,
                reset_required: false,
                changes,
            })
        }
    }
}

/// Keyset-paginated bootstrap or delta sync of `user`'s materialized remote entities.
pub(crate) fn sync_since(
    ctx: &Ctx,
    user: &UserName,
    cursor: SyncCursor,
    limit: usize,
) -> Fallible<EntitySyncPage> {
    check_args(cursor, limit)?;
    let normalized = match cursor {
        SyncCursor::Delta(0) => SyncCursor::START,
        other => other,
    };

    let selected = shared_db(ctx)?
        .get(ctx)?
        .read_transaction(|sql| select_sync_page(sql, user.as_str(), normalized, limit))?;

    if selected.reset_required {
        return Ok(EntitySyncPage {
            latest_seq: selected.latest_seq,
            next_cursor: SyncCursor::START,
            has_more: false,
            reset_required: true,
            changes: Vec::new(),
        });
    }

    let accounts: AccountView = ctx
        .ports()
        .get::<dyn Providers>()
        .map_or_else(AccountView::default, |p| p.account_view(user));

    let changes = selected
        .changes
        .into_iter()
        .map(|(seq, change)| match change {
            RawChange::Item(stored) => {
                let unavailable = effective_delivery(
                    &stored.entity.sources,
                    &accounts,
                    false,
                    stored.persisted_unavailable,
                )
                .err();
                EntityChange::Upsert {
                    entity: Box::new(stored.entity),
                    unavailable,
                }
            }
            RawChange::Tombstone(id) => EntityChange::Tombstone { id, seq },
            RawChange::Alias { from_id, to_id } => EntityChange::Alias {
                from_id,
                to_id,
                seq,
            },
        })
        .collect();

    Ok(EntitySyncPage {
        latest_seq: selected.latest_seq,
        next_cursor: selected.next_cursor,
        has_more: selected.has_more,
        reset_required: false,
        changes,
    })
}
