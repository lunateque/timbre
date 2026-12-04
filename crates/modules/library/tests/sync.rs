#![expect(
    clippy::unwrap_used,
    reason = "integration test setup helpers must fail the test on error"
)]

//! Behavioral tests for library delta sync (`Catalog::sync_since`), v1 -> v2
//! migration backfill, tombstones (including `albums::regroup`), and `Track.validator`.

#[expect(
    dead_code,
    reason = "shared test fixture exposes helpers used across other integration tests"
)]
mod support;

use std::collections::BTreeSet;
use support::Fixture;
use timbre_edge_sqlite::Database;
use timbre_edge_sqlite::rusqlite::params;
use timbre_kernel::catalog::{CatalogEntityKind, Track};
use timbre_kernel::{MAX_PAGE_LIMIT, SyncCursor, failures::PAGE_TOO_LARGE};

struct Drained {
    latest: u64,
    artists: Vec<String>,
    albums: Vec<String>,
    tracks: Vec<Track>,
    tombstones: Vec<(CatalogEntityKind, String)>,
}

fn drain_sync(ctx: &timbre_kernel::Ctx, mut cursor: SyncCursor, limit: usize) -> Drained {
    let catalog = Fixture::catalog(ctx);
    let mut artists = Vec::new();
    let mut albums = Vec::new();
    let mut tracks = Vec::new();
    let mut tombstones = Vec::new();
    let mut latest = 0;
    let mut converged = false;
    for _ in 0..200 {
        let page = catalog.sync_since(ctx, cursor, limit).unwrap();
        assert!(!page.reset_required);
        let count =
            page.artists.len() + page.albums.len() + page.tracks.len() + page.tombstones.len();
        assert!(count <= limit, "page exceeded limit {limit}: {count}");
        artists.extend(page.artists.into_iter().map(|a| a.id));
        albums.extend(page.albums.into_iter().map(|a| a.id));
        tracks.extend(page.tracks);
        tombstones.extend(page.tombstones.into_iter().map(|t| (t.kind, t.id)));
        if !page.has_more {
            assert_eq!(page.next_cursor, SyncCursor::Delta(page.latest_seq));
            latest = page.latest_seq;
            converged = true;
            break;
        }
        assert_ne!(page.next_cursor, cursor, "cursor must advance");
        cursor = page.next_cursor;
    }
    assert!(converged, "sync pagination did not converge");
    Drained {
        latest,
        artists,
        albums,
        tracks,
        tombstones,
    }
}

#[test]
fn sync_since_paginates_losslessly_and_enforces_limit() {
    let fixture = Fixture::new(&["music"]);
    for (file, title, album, artist, num) in [
        ("a/01.flac", "One", "Alpha", "Artist A", "1"),
        ("a/02.flac", "Two", "Alpha", "Artist A", "2"),
        ("b/01.flac", "Three", "Beta", "Artist B", "1"),
    ] {
        fixture.flac(
            file,
            &[
                ("TITLE", title),
                ("ALBUM", album),
                ("ARTIST", artist),
                ("TRACKNUMBER", num),
            ],
        );
    }
    fixture.scan(false);

    let ctx = fixture.ctx();
    let catalog = Fixture::catalog(&ctx);
    assert_eq!(
        catalog
            .sync_since(&ctx, SyncCursor::START, MAX_PAGE_LIMIT + 1)
            .unwrap_err()
            .code(),
        PAGE_TOO_LARGE
    );

    let d1 = drain_sync(&ctx, SyncCursor::START, 1);
    assert!(d1.latest > 0);
    assert_eq!(d1.tombstones, []);
    assert_eq!(d1.artists.len(), 2);
    assert_eq!(d1.albums.len(), 2);
    assert_eq!(d1.tracks.len(), 3);
    assert_eq!(
        d1.artists.iter().collect::<BTreeSet<_>>().len(),
        d1.artists.len()
    );
    assert_eq!(
        d1.albums.iter().collect::<BTreeSet<_>>().len(),
        d1.albums.len()
    );
    assert_eq!(
        d1.tracks
            .iter()
            .map(|t| &t.id)
            .collect::<BTreeSet<_>>()
            .len(),
        d1.tracks.len()
    );
    for track in &d1.tracks {
        let val = track.validator.as_deref().expect("validator must be set");
        assert_eq!(val.len(), 32);
        assert!(val.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(track.container.as_deref(), Some("flac"));
        assert_eq!(track.codec.as_deref(), Some("flac"));
    }

    let d2 = drain_sync(&ctx, SyncCursor::START, 2);
    assert_eq!(d2.latest, d1.latest);
    assert_eq!(
        d2.artists.into_iter().collect::<BTreeSet<_>>(),
        d1.artists.into_iter().collect::<BTreeSet<_>>()
    );
    assert_eq!(
        d2.albums.into_iter().collect::<BTreeSet<_>>(),
        d1.albums.into_iter().collect::<BTreeSet<_>>()
    );
    assert_eq!(
        d2.tracks.into_iter().map(|t| t.id).collect::<BTreeSet<_>>(),
        d1.tracks.into_iter().map(|t| t.id).collect::<BTreeSet<_>>()
    );

    let caught_up = catalog
        .sync_since(&ctx, SyncCursor::Delta(d1.latest), 50)
        .unwrap();
    assert!(!caught_up.has_more);
    assert_eq!(caught_up.next_cursor, SyncCursor::Delta(d1.latest));
    assert_eq!(caught_up.artists, []);
    assert_eq!(caught_up.albums, []);
    assert_eq!(caught_up.tracks, []);
    assert_eq!(caught_up.tombstones, []);
}

#[test]
fn validator_tracks_file_replacement_and_regroup_emits_album_tombstone() {
    let fixture = Fixture::new(&["music"]);
    fixture.flac(
        "album/01.flac",
        &[
            ("TITLE", "First"),
            ("ALBUM", "Original Album"),
            ("ARTIST", "Solo"),
            ("TRACKNUMBER", "1"),
        ],
    );
    fixture.flac(
        "album/02.flac",
        &[
            ("TITLE", "Second"),
            ("ALBUM", "Original Album"),
            ("ARTIST", "Solo"),
            ("TRACKNUMBER", "2"),
        ],
    );
    fixture.scan(false);

    let ctx = fixture.ctx();
    let catalog = Fixture::catalog(&ctx);
    let initial = catalog.sync_since(&ctx, SyncCursor::START, 100).unwrap();
    let old_album_id = initial.albums[0].id.clone();
    let first = fixture.track("First");
    let old_validator = first.validator.clone().unwrap();

    // In-place replacement keeps track.id stable but produces a new validator.
    fixture.flac(
        "album/01.flac",
        &[
            ("TITLE", "First"),
            ("ALBUM", "Original Album"),
            ("ARTIST", "Solo"),
            ("TRACKNUMBER", "1"),
            ("COMMENT", "remastered lossless replacement payload"),
        ],
    );
    fixture.scan(false);
    let after_replace = catalog.sync_since(&ctx, initial.next_cursor, 100).unwrap();
    let replaced = after_replace
        .tracks
        .iter()
        .find(|t| t.id == first.id)
        .expect("replaced track must appear in delta sync");
    assert_ne!(replaced.validator.as_deref(), Some(old_validator.as_str()));

    // Retagging both tracks to a new album triggers regroup to tombstone old_album_id.
    for (file, title, num) in [
        ("album/01.flac", "First", "1"),
        ("album/02.flac", "Second", "2"),
    ] {
        fixture.flac(
            file,
            &[
                ("TITLE", title),
                ("ALBUM", "Regrouped Album"),
                ("ARTIST", "Solo"),
                ("TRACKNUMBER", num),
            ],
        );
    }
    fixture.scan(false);
    let after_regroup = catalog
        .sync_since(&ctx, after_replace.next_cursor, 100)
        .unwrap();
    assert!(
        after_regroup
            .tombstones
            .iter()
            .any(|t| t.kind == CatalogEntityKind::Album && t.id == old_album_id),
        "regroup must tombstone replaced album id {old_album_id}: {:?}",
        after_regroup.tombstones
    );
    let new_album_id = after_regroup
        .albums
        .iter()
        .find(|a| a.name == "Regrouped Album")
        .expect("new regrouped album must appear")
        .id
        .clone();
    assert_ne!(new_album_id, old_album_id);
}

#[test]
fn deleting_tracks_emits_track_album_and_artist_tombstones() {
    let fixture = Fixture::new(&["music"]);
    fixture.flac(
        "album/01.flac",
        &[("TITLE", "First"), ("ALBUM", "Solo LP"), ("ARTIST", "Solo")],
    );
    fixture.flac(
        "album/02.flac",
        &[
            ("TITLE", "Second"),
            ("ALBUM", "Solo LP"),
            ("ARTIST", "Solo"),
        ],
    );
    fixture.scan(false);
    let ctx = fixture.ctx();
    let catalog = Fixture::catalog(&ctx);
    let initial = catalog.sync_since(&ctx, SyncCursor::START, 100).unwrap();
    let album_id = initial.albums[0].id.clone();
    let solo_id = initial.artists[0].id.clone();
    let first = fixture.track("First");
    let second = fixture.track("Second");

    fixture.remove("album/02.flac");
    fixture.scan(false);
    let after_one = catalog.sync_since(&ctx, initial.next_cursor, 100).unwrap();
    assert!(
        after_one
            .tombstones
            .iter()
            .any(|t| t.kind == CatalogEntityKind::Track && t.id == second.id)
    );
    let shrunk = after_one
        .albums
        .iter()
        .find(|a| a.id == album_id)
        .expect("album losing a track must be re-emitted");
    assert_eq!(shrunk.song_count, 1);

    fixture.remove("album/01.flac");
    fixture.scan(false);
    let after_all = catalog
        .sync_since(&ctx, after_one.next_cursor, 100)
        .unwrap();
    for expected in [
        (CatalogEntityKind::Track, first.id.as_str()),
        (CatalogEntityKind::Album, album_id.as_str()),
        (CatalogEntityKind::Artist, solo_id.as_str()),
    ] {
        assert!(
            after_all
                .tombstones
                .iter()
                .any(|t| (t.kind, t.id.as_str()) == expected),
            "missing tombstone {expected:?}: {:?}",
            after_all.tombstones
        );
    }
}

#[test]
fn v1_to_v2_migration_backfills_existing_rows_for_sync_since_zero() {
    let fixture = Fixture::new(&["music"]);
    fixture.flac(
        "legacy/01.flac",
        &[
            ("TITLE", "Legacy Song"),
            ("ALBUM", "Legacy Album"),
            ("ARTIST", "Legacy Artist"),
        ],
    );
    fixture.scan(false);
    let src_ctx = fixture.ctx();
    let shared = src_ctx
        .resource::<timbre_edge_sqlite::SharedDatabase>()
        .unwrap();
    let src_db = shared.get(&src_ctx).unwrap();
    let (album_meta, track_source, raw_group): (String, String, String) = src_db
        .read(|sql| {
            let (meta, raw) = sql
                .query_row(
                    "SELECT mature_metadata, raw_group FROM library_albums LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let src = sql
                .query_row("SELECT source FROM library_tracks LIMIT 1", [], |r| {
                    r.get(0)
                })
                .unwrap();
            Ok((meta, src, raw))
        })
        .unwrap();

    let v1_path = fixture.data("v1-upgrade.db");
    let db = Database::open(&v1_path).unwrap();
    db.write(|sql| {
        sql.execute_batch(
            "CREATE TABLE kernel_migrations (\
               module TEXT NOT NULL, version INTEGER NOT NULL,\
               applied_at TEXT NOT NULL DEFAULT (datetime('now')),\
               PRIMARY KEY (module, version)\
             ) WITHOUT ROWID;",
        )
        .unwrap();
        sql.execute_batch(include_str!("../src/schema.sql"))
            .unwrap();
        sql.execute(
            "INSERT INTO kernel_migrations(module, version) VALUES('library', 1)",
            [],
        )
        .unwrap();
        sql.execute(
            "INSERT INTO library_artists(id,artist_key,name,order_name,folded_name) \
             VALUES(1,'name:legacy artist','Legacy Artist','legacy artist','legacy artist')",
            [],
        )
        .unwrap();
        sql.execute(
            "INSERT INTO library_albums(id,album_key,key_source,raw_group,name,order_name,\
             artist_order,display_artist,mature_metadata,song_count,duration_ms,created,\
             folded_name,folded_artist) \
             VALUES(1,'folder:1','folder',?1,'Legacy Album','legacy album','legacy artist',\
             'Legacy Artist',?2,1,1000,1700000000000,'legacy album','legacy artist')",
            params![raw_group, album_meta],
        )
        .unwrap();
        sql.execute(
            "INSERT INTO library_tracks(id,canonical,album_id,title,order_name,folded_name,\
             folded_artist,size,mtime,source,art_front,created) \
             VALUES(1,X'61',1,'Legacy Song','legacy song','legacy song','legacy artist',\
             4096,'1700000000000000000',?1,0,1700000000000)",
            params![track_source],
        )
        .unwrap();
        sql.execute(
            "INSERT INTO library_credits(album_id,position,artist_id,credit_name,role,join_phrase) \
             VALUES(1,0,1,'Legacy Artist','albumartist','')",
            [],
        )
        .unwrap();
        Ok(())
    })
    .unwrap();
    drop(db);

    let (upgraded_ctx, _rt) = fixture.ctx_with(v1_path, false);
    let drained = drain_sync(&upgraded_ctx, SyncCursor::START, 1);
    assert_eq!(drained.latest, 3);
    assert_eq!(drained.artists, vec!["1"]);
    assert_eq!(drained.albums, vec!["1"]);
    assert_eq!(drained.tracks.len(), 1);
    assert_eq!(drained.tracks[0].id, "1");
    assert_eq!(drained.tracks[0].title, "Legacy Song");
    assert!(drained.tracks[0].validator.is_some());
    assert_eq!(drained.tombstones, []);
}
