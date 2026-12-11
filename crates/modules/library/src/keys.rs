//! Strong recording keys per track (`library_track_keys`) and their lookup.

use crate::store::{all, exec};
use timbre_edge_sqlite::rusqlite::{Connection, params};
use timbre_edge_tags::Fields;
use timbre_kernel::Fallible;
use timbre_kernel::catalog::{KeyedTrack, TrackKey, normalize_key};
use timbre_kernel::page::Window;

const fn label(key: TrackKey) -> &'static str {
    match key {
        TrackKey::Isrc => "isrc",
        TrackKey::RecordingMbid => "mbid",
    }
}

/// Replace the stored keys of `track` with the ones its tags carry now.
pub(crate) fn write(sql: &Connection, track: i64, fields: &Fields) -> Fallible {
    exec(
        sql,
        "DELETE FROM library_track_keys WHERE track_id=?1",
        [track],
    )?;
    let isrcs = fields.isrc.iter().map(|raw| (TrackKey::Isrc, raw.as_str()));
    let mbid = fields
        .musicbrainz_recording_id
        .as_deref()
        .map(|raw| (TrackKey::RecordingMbid, raw));
    for (key, raw) in isrcs.chain(mbid) {
        if let Some(value) = normalize_key(key, raw) {
            exec(
                sql,
                "INSERT OR IGNORE INTO library_track_keys(track_id,kind,value) VALUES(?1,?2,?3)",
                params![track, label(key), value],
            )?;
        }
    }
    Ok(())
}

/// Tracks carrying any of `values` for `key`.
pub(crate) fn lookup(
    sql: &Connection,
    key: TrackKey,
    values: &[&str],
) -> Fallible<Vec<KeyedTrack>> {
    Window::check_limit(values.len())?;
    let mut out = Vec::new();
    for value in values {
        let rows = all(
            sql,
            "SELECT track_id FROM library_track_keys WHERE kind=?1 AND value=?2 ORDER BY track_id",
            params![label(key), value],
            |row| row.get::<_, i64>(0),
        )?;
        out.extend(rows.into_iter().map(|track| KeyedTrack {
            value: (*value).to_owned(),
            track_id: track.to_string(),
        }));
    }
    Ok(out)
}
