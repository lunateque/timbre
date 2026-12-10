//! Implementation of the kernel `Playlists` port.

use crate::PlaylistsModule;
use crate::config::shared_db;
use crate::edits;
use crate::failures::PlaylistsFailure;
use crate::log_events;
use crate::scope::{self, ResolvedTracks, can_see_remote, is_remote_id};
use crate::store::{self, NewPlaylist, PlaylistRow};
use crate::validate::{
    check_actor, check_comment, check_name, check_playlist_id, check_track_id, new_playlist_id,
    stored_owner,
};
use std::collections::BTreeSet;
use std::time::Duration;
use timbre_kernel::clock::{from_unix_millis, now_unix_millis};
use timbre_kernel::identity::UserName;
use timbre_kernel::page::{Page, PageRequest, Window};
use timbre_kernel::playlists::{
    CreatePlaylist, PlaylistDetail, PlaylistSummary, PlaylistSyncPage, Playlists, UpdatePlaylist,
};
use timbre_kernel::{Ctx, Fallible, SyncCursor, log};

/// Compute visible `(song_count, duration)` for one playlist row.
pub(crate) fn summary_from_counts(
    ctx: &Ctx,
    actor: &UserName,
    owner: &str,
    counts: &[(String, u64)],
) -> Fallible<(u64, Duration)> {
    let refs: Vec<&str> = counts.iter().map(|(id, _)| id.as_str()).collect();
    let (resolved, allow_remote) = ResolvedTracks::resolve_single(ctx, actor, owner, &refs)?;
    Ok(resolved.tally(counts, allow_remote))
}

/// Filter `raw_entries` in `actor`'s scope for a playlist owned by `owner`.
fn visible_entries(
    ctx: &Ctx,
    actor: &UserName,
    owner: &str,
    raw_entries: Vec<String>,
) -> Fallible<(Vec<String>, u64, Duration)> {
    let refs: Vec<&str> = raw_entries.iter().map(String::as_str).collect();
    let (resolved, allow_remote) = ResolvedTracks::resolve_single(ctx, actor, owner, &refs)?;
    Ok(resolved.filter_entries(raw_entries, allow_remote))
}

pub(crate) fn to_summary(
    row: PlaylistRow,
    song_count: u64,
    duration: Duration,
) -> Fallible<PlaylistSummary> {
    Ok(PlaylistSummary {
        id: row.id,
        name: row.name,
        comment: row.comment,
        owner: stored_owner(&row.owner)?,
        public: row.public,
        song_count,
        duration,
        created_at: from_unix_millis(row.created_at),
        updated_at: from_unix_millis(row.updated_at),
    })
}

/// Enforce read visibility: another user's private playlist answers `NotFound`
/// so callers cannot probe whether a playlist id exists.
fn check_readable(row: &PlaylistRow, actor: &UserName) -> Fallible {
    if row.owner != actor.as_str() && !row.public {
        return Err(PlaylistsFailure::NotFound.boxed());
    }
    Ok(())
}

/// Enforce ownership for mutations: private playlists of other users answer
/// `NotFound`; public playlists of other users answer `Forbidden`.
pub(crate) fn check_owner(row: &PlaylistRow, actor: &UserName) -> Fallible {
    if row.owner == actor.as_str() {
        return Ok(());
    }
    if row.public {
        Err(PlaylistsFailure::Forbidden.boxed())
    } else {
        Err(PlaylistsFailure::NotFound.boxed())
    }
}

impl Playlists for PlaylistsModule {
    fn list(
        &self,
        ctx: &Ctx,
        actor: &UserName,
        owner: Option<&UserName>,
        page: PageRequest<'_>,
    ) -> Fallible<Page<PlaylistSummary>> {
        check_actor(ctx, actor)?;
        let mut win = Window::new(page)?;
        let (rows, has_more, counts_by_list) =
            shared_db(ctx)?.get(ctx)?.read_transaction(|sql| {
                let mut rows = store::list_visible(sql, actor, owner, win)?;
                // Truncate the lookahead row before loading entry counts.
                let more = win.advance(rows.len());
                rows.truncate(win.count());
                let mut counts = Vec::with_capacity(rows.len());
                for row in &rows {
                    counts.push(store::entry_counts_of(sql, &row.id)?);
                }
                Ok((rows, more, counts))
            })?;
        // Batch local ids across the page and remote ids strictly for rows owned by `actor`.
        let mut local_refs = Vec::new();
        let mut remote_refs = Vec::new();
        for (row, counts) in rows.iter().zip(&counts_by_list) {
            let allow_remote = can_see_remote(ctx, &row.owner, actor);
            for (id, _) in counts {
                if is_remote_id(id) {
                    if allow_remote {
                        remote_refs.push(id.as_str());
                    }
                } else {
                    local_refs.push(id.as_str());
                }
            }
        }
        let resolved = ResolvedTracks::resolve(ctx, actor, &local_refs, &remote_refs)?;
        let mut summaries = Vec::with_capacity(rows.len());
        for (row, counts) in rows.into_iter().zip(counts_by_list) {
            let allow_remote = can_see_remote(ctx, &row.owner, actor);
            let (count, duration) = resolved.tally(&counts, allow_remote);
            match to_summary(row, count, duration) {
                Ok(summary) => summaries.push(summary),
                Err(failure) if failure.code() == crate::failures::STORED_OWNER_INVALID => {
                    log!(ctx, warn, log_events::STORED_OWNER_INVALID);
                }
                Err(failure) => return Err(failure),
            }
        }
        let next = has_more.then(|| timbre_kernel::Cursor::new(win.offset().to_string()));
        Ok(Page {
            items: summaries,
            next,
        })
    }

    fn get(
        &self,
        ctx: &Ctx,
        actor: &UserName,
        id: &str,
        entries: PageRequest<'_>,
    ) -> Fallible<PlaylistDetail> {
        check_actor(ctx, actor)?;
        let id = check_playlist_id(id)?;
        let win = Window::new(entries)?;
        let (row, raw_entries) = shared_db(ctx)?.get(ctx)?.read_transaction(|sql| {
            let row = store::by_id(sql, id)?.ok_or_else(|| PlaylistsFailure::NotFound.boxed())?;
            check_readable(&row, actor)?;
            let tracks = store::entries_of(sql, &row.id)?;
            Ok((row, tracks))
        })?;
        let (kept, song_count, duration) = visible_entries(ctx, actor, &row.owner, raw_entries)?;
        let page_slice: Vec<String> = kept
            .into_iter()
            .skip(win.offset())
            .take(win.lookahead())
            .collect();
        Ok(PlaylistDetail {
            summary: to_summary(row, song_count, duration)?,
            entries: win.page(page_slice),
        })
    }

    fn create(
        &self,
        ctx: &Ctx,
        actor: &UserName,
        input: &CreatePlaylist<'_>,
    ) -> Fallible<PlaylistSummary> {
        check_actor(ctx, actor)?;
        let settings = self.settings()?;
        let name = check_name(input.name)?;
        let comment = check_comment(input.comment)?;
        if input.tracks.len() > settings.max_tracks_per_playlist {
            return Err(PlaylistsFailure::LimitReached(
                "Playlist exceeds the configured track limit.",
            )
            .boxed());
        }
        for &track in input.tracks {
            check_track_id(track)?;
            scope::validate_write_track(ctx, track)?;
        }
        let id = new_playlist_id()?;
        let now = now_unix_millis();
        shared_db(ctx)?.get(ctx)?.write(|sql| {
            store::insert(
                sql,
                NewPlaylist {
                    id: &id,
                    owner: actor,
                    name,
                    comment,
                    public: input.public,
                    now,
                    tracks: input.tracks,
                    max_per_user: settings.max_playlists_per_user,
                    max_total_entries: settings.max_total_entries_per_user,
                },
            )
        })?;
        let raw_entries: Vec<String> = input.tracks.iter().map(|&s| s.to_owned()).collect();
        let (_, song_count, duration) = visible_entries(ctx, actor, actor.as_str(), raw_entries)?;
        log!(
            ctx,
            info,
            log_events::CREATED,
            id = id.as_str(),
            owner = actor.as_str(),
            public = input.public,
            tracks = song_count
        );
        Ok(PlaylistSummary {
            id,
            name: name.to_owned(),
            comment: comment.map(str::to_owned),
            owner: actor.clone(),
            public: input.public,
            song_count,
            duration,
            created_at: from_unix_millis(now),
            updated_at: from_unix_millis(now),
        })
    }

    fn update(
        &self,
        ctx: &Ctx,
        actor: &UserName,
        id: &str,
        changes: &UpdatePlaylist<'_>,
    ) -> Fallible<PlaylistSummary> {
        let settings = self.settings()?;
        edits::run_update(ctx, actor, id, changes, settings)
    }

    fn delete(&self, ctx: &Ctx, actor: &UserName, id: &str) -> Fallible {
        check_actor(ctx, actor)?;
        let id = check_playlist_id(id)?;
        shared_db(ctx)?.get(ctx)?.write(|sql| {
            let row = store::by_id(sql, id)?.ok_or_else(|| PlaylistsFailure::NotFound.boxed())?;
            check_owner(&row, actor)?;
            store::delete_by_id(sql, id, &row.owner, row.public)
        })?;
        log!(
            ctx,
            info,
            log_events::DELETED,
            id = id,
            owner = actor.as_str()
        );
        Ok(())
    }

    fn sync_since(
        &self,
        ctx: &Ctx,
        actor: &UserName,
        cursor: SyncCursor,
        limit: usize,
    ) -> Fallible<PlaylistSyncPage> {
        crate::sync_read::sync_since(ctx, actor, cursor, limit)
    }

    fn referenced_tracks(
        &self,
        ctx: &Ctx,
        owner: &UserName,
        candidates: &[&str],
    ) -> Fallible<Vec<String>> {
        check_actor(ctx, owner)?;
        Window::check_limit(candidates.len())?;
        let mut set = BTreeSet::new();
        for &id in candidates {
            set.insert(check_track_id(id)?);
        }
        if set.is_empty() {
            return Ok(Vec::new());
        }
        let unique: Vec<&str> = set.into_iter().collect();
        shared_db(ctx)?
            .get(ctx)?
            .read_transaction(|sql| store::referenced_tracks(sql, owner, &unique))
    }
}
