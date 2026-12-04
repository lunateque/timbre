//! Targeted edge-case tests for library delta sync: `limit == 0`,
//! `reset_required`, identical-tag in-place file replacement, surviving artist
//! album-count decrements, and ungrouped v1 tracks during v1 -> v2 migration.

#[expect(
    dead_code,
    reason = "shared test fixture exposes helpers used across other integration tests"
)]
mod support;

use std::time::{Duration, SystemTime};
use support::Fixture;
use timbre_edge_sqlite::{Database, SharedDatabase, rusqlite::params};
use timbre_kernel::catalog::CatalogEntityKind;

#[test]
fn sync_since_rejects_zero_limit_and_reports_reset_required() {
    let fixture = Fixture::new(&["music"]);
    fixture.flac(
        "a/01.flac",
        &[("TITLE", "One"), ("ALBUM", "Alpha"), ("ARTIST", "Solo")],
    );
    fixture.scan(false);

    let ctx = fixture.ctx();
    let catalog = Fixture::catalog(&ctx);
    let err = catalog.sync_since(&ctx, 0, 0).unwrap_err();
    assert_eq!(err.code(), timbre_library::failures::INVALID_INPUT);
    assert_eq!(err.status(), 400);

    let full = catalog.sync_since(&ctx, 0, 50).unwrap();
    assert!(!full.reset_required);
    assert!(full.latest_seq >= 3);

    // Cursor ahead of server latest_seq requires a full reset.
    let ahead = catalog.sync_since(&ctx, full.latest_seq + 1, 50).unwrap();
    assert!(ahead.reset_required);
    assert_eq!(ahead.next_since, 0);
    assert!(!ahead.has_more);
    assert_eq!(ahead.artists, []);
    assert_eq!(ahead.albums, []);
    assert_eq!(ahead.tracks, []);
    assert_eq!(ahead.tombstones, []);

    // Cursor older than pruned_through_seq requires reset, while since=0 still works.
    let shared = ctx.resource::<SharedDatabase>().unwrap();
    let db = shared.get(&ctx).unwrap();
    db.write(|sql| {
        sql.execute(
            "UPDATE library_state SET pruned_through_seq = ?1 WHERE id = 1",
            [i64::try_from(full.latest_seq).unwrap()],
        )
        .unwrap();
        Ok(())
    })
    .unwrap();

    let behind = catalog.sync_since(&ctx, 1, 50).unwrap();
    assert!(behind.reset_required);
    assert_eq!(behind.next_since, 0);
    assert_eq!(behind.tracks, []);

    let resync = catalog.sync_since(&ctx, 0, 50).unwrap();
    assert!(!resync.reset_required);
    assert_eq!(resync.tracks.len(), 1);
}

#[test]
fn identical_tag_file_replacement_updates_validator_and_change_seq() {
    let fixture = Fixture::new(&["music"]);
    let tags = [
        ("TITLE", "Stable Title"),
        ("ALBUM", "Stable Album"),
        ("ARTIST", "Stable Artist"),
        ("TRACKNUMBER", "1"),
    ];
    fixture.flac("a/01.flac", &tags);
    fixture.scan(false);

    let ctx = fixture.ctx();
    let catalog = Fixture::catalog(&ctx);
    let initial = catalog.sync_since(&ctx, 0, 50).unwrap();
    let before = fixture.track("Stable Title");
    let old_validator = before.validator.clone().unwrap();

    // Rewrite with identical tags and advance mtime so only file metadata changes.
    fixture.flac("a/01.flac", &tags);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(fixture.path("a/01.flac"))
        .unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(120))
        .unwrap();
    drop(file);

    fixture.scan(false);
    let delta = catalog.sync_since(&ctx, initial.next_since, 50).unwrap();
    assert!(!delta.reset_required);
    let updated = delta
        .tracks
        .iter()
        .find(|t| t.id == before.id)
        .expect("in-place replaced track with identical tags must appear in delta sync");
    assert_eq!(updated.title, before.title);
    assert_ne!(updated.validator.as_deref(), Some(old_validator.as_str()));
}

#[test]
fn surviving_artist_is_re_emitted_when_one_of_two_albums_is_deleted() {
    let fixture = Fixture::new(&["music"]);
    fixture.flac(
        "first/01.flac",
        &[("TITLE", "A1"), ("ALBUM", "Album One"), ("ARTIST", "Duo")],
    );
    fixture.flac(
        "second/01.flac",
        &[("TITLE", "B1"), ("ALBUM", "Album Two"), ("ARTIST", "Duo")],
    );
    fixture.scan(false);

    let ctx = fixture.ctx();
    let catalog = Fixture::catalog(&ctx);
    let initial = catalog.sync_since(&ctx, 0, 50).unwrap();
    assert_eq!(initial.artists.len(), 1);
    assert_eq!(initial.artists[0].album_count, 2);
    let artist_id = initial.artists[0].id.clone();

    fixture.remove("second/01.flac");
    fixture.scan(false);
    let delta = catalog.sync_since(&ctx, initial.next_since, 50).unwrap();
    let artist = delta
        .artists
        .iter()
        .find(|a| a.id == artist_id)
        .expect("surviving artist whose album_count decremented must be re-emitted");
    assert_eq!(artist.album_count, 1);
    assert!(
        delta
            .tombstones
            .iter()
            .any(|t| t.kind == CatalogEntityKind::Album)
    );
}

fn seed_v1_with_ungrouped(
    v1_path: &std::path::Path,
    raw_group: &str,
    album_meta: &str,
    track_source: &str,
) -> timbre_kernel::Fallible {
    let db = Database::open(v1_path)?;
    db.write(|sql| {
        sql.execute_batch(
            "CREATE TABLE kernel_migrations (\
               module TEXT NOT NULL, version INTEGER NOT NULL,\
               applied_at TEXT NOT NULL DEFAULT (datetime('now')),\
               PRIMARY KEY (module, version)\
             ) WITHOUT ROWID;",
        )
        .map_err(timbre_edge_sqlite::failures::query_error)?;
        sql.execute_batch(include_str!("../src/schema.sql"))
            .map_err(timbre_edge_sqlite::failures::query_error)?;
        sql.execute(
            "INSERT INTO kernel_migrations(module, version) VALUES('library', 1)",
            [],
        )
        .map_err(timbre_edge_sqlite::failures::query_error)?;
        sql.execute(
            "INSERT INTO library_artists(id,artist_key,name,order_name,folded_name) \
             VALUES(1,'name:legacy artist','Legacy Artist','legacy artist','legacy artist')",
            [],
        )
        .map_err(timbre_edge_sqlite::failures::query_error)?;
        sql.execute(
            "INSERT INTO library_albums(id,album_key,key_source,raw_group,name,order_name,\
             artist_order,display_artist,mature_metadata,song_count,duration_ms,created,\
             folded_name,folded_artist) \
             VALUES(1,'folder:1','folder',?1,'Legacy Album','legacy album','legacy artist',\
             'Legacy Artist',?2,1,1000,1700000000000,'legacy album','legacy artist')",
            params![raw_group, album_meta],
        )
        .map_err(timbre_edge_sqlite::failures::query_error)?;
        sql.execute(
            "INSERT INTO library_tracks(id,canonical,album_id,title,order_name,folded_name,\
             folded_artist,size,mtime,source,art_front,created) \
             VALUES(1,X'61',1,'Grouped','grouped','grouped','legacy artist',\
             4096,'1700000000000000000',?1,0,1700000000000)",
            params![track_source],
        )
        .map_err(timbre_edge_sqlite::failures::query_error)?;
        sql.execute(
            "INSERT INTO library_tracks(id,canonical,album_id,title,order_name,folded_name,\
             folded_artist,size,mtime,source,art_front,created) \
             VALUES(2,X'62',NULL,'Ungrouped','ungrouped','ungrouped','legacy artist',\
             4096,'1700000000000000000',?1,0,1700000000000)",
            params![track_source],
        )
        .map_err(timbre_edge_sqlite::failures::query_error)?;
        sql.execute(
            "INSERT INTO library_credits(album_id,position,artist_id,credit_name,role,join_phrase) \
             VALUES(1,0,1,'Legacy Artist','albumartist','')",
            [],
        )
        .map_err(timbre_edge_sqlite::failures::query_error)?;
        Ok(())
    })
}

#[test]
fn v1_to_v2_migration_omits_ungrouped_tracks_from_sync_since_zero() {
    let fixture = Fixture::new(&["music"]);
    fixture.flac(
        "legacy/01.flac",
        &[
            ("TITLE", "Grouped"),
            ("ALBUM", "Legacy Album"),
            ("ARTIST", "Legacy Artist"),
        ],
    );
    fixture.scan(false);

    let src_ctx = fixture.ctx();
    let src_shared = src_ctx.resource::<SharedDatabase>().unwrap();
    let src_db = src_shared.get(&src_ctx).unwrap();
    let (album_meta, track_source, raw_group): (String, String, String) = src_db
        .read(|sql| {
            let meta = sql
                .query_row(
                    "SELECT mature_metadata FROM library_albums LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let raw = sql
                .query_row("SELECT raw_group FROM library_albums LIMIT 1", [], |r| {
                    r.get(0)
                })
                .unwrap();
            let src = sql
                .query_row("SELECT source FROM library_tracks LIMIT 1", [], |r| {
                    r.get(0)
                })
                .unwrap();
            Ok((meta, src, raw))
        })
        .unwrap();

    let v1_path = fixture.data("v1-ungrouped.db");
    seed_v1_with_ungrouped(&v1_path, &raw_group, &album_meta, &track_source).unwrap();

    let (upgraded_ctx, _rt) = fixture.ctx_with(v1_path, false);
    let page = Fixture::catalog(&upgraded_ctx)
        .sync_since(&upgraded_ctx, 0, 50)
        .unwrap();
    assert!(!page.reset_required);
    assert_eq!(page.latest_seq, 3);
    assert_eq!(page.tracks.len(), 1);
    assert_eq!(page.tracks[0].id, "1");
}
