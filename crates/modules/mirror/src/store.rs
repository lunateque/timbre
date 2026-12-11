//! SQLite queries for `mirror_stars` and `mirror_playlists`: what a mirror
//! pass created, so the next pass can update or remove exactly that.

use timbre_edge_sqlite::failures::query_error;
use timbre_edge_sqlite::rusqlite::{Connection, params};
use timbre_kernel::Fallible;

pub(crate) fn stars(sql: &Connection, owner: &str, provider: &str) -> Fallible<Vec<String>> {
    sql.prepare_cached("SELECT track FROM mirror_stars WHERE owner=?1 AND provider=?2")
        .map_err(query_error)?
        .query_map(params![owner, provider], |row| row.get(0))
        .map_err(query_error)?
        .collect::<Result<Vec<String>, _>>()
        .map_err(query_error)
}

pub(crate) fn add_stars(
    sql: &Connection,
    owner: &str,
    provider: &str,
    tracks: &[String],
) -> Fallible {
    let mut insert = sql
        .prepare_cached(
            "INSERT INTO mirror_stars (owner,provider,track) VALUES (?1,?2,?3) \
             ON CONFLICT(owner,track) DO NOTHING",
        )
        .map_err(query_error)?;
    for track in tracks {
        insert
            .execute(params![owner, provider, track])
            .map_err(query_error)?;
    }
    Ok(())
}

pub(crate) fn remove_stars(sql: &Connection, owner: &str, tracks: &[String]) -> Fallible {
    let mut delete = sql
        .prepare_cached("DELETE FROM mirror_stars WHERE owner=?1 AND track=?2")
        .map_err(query_error)?;
    for track in tracks {
        delete.execute(params![owner, track]).map_err(query_error)?;
    }
    Ok(())
}

/// `(remote playlist ref, local playlist id)` pairs mirrored from `provider`.
pub(crate) fn playlists(
    sql: &Connection,
    owner: &str,
    provider: &str,
) -> Fallible<Vec<(String, String)>> {
    sql.prepare_cached(
        "SELECT remote,playlist_id FROM mirror_playlists WHERE owner=?1 AND provider=?2",
    )
    .map_err(query_error)?
    .query_map(params![owner, provider], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })
    .map_err(query_error)?
    .collect::<Result<Vec<(String, String)>, _>>()
    .map_err(query_error)
}

pub(crate) fn set_playlist(
    sql: &Connection,
    owner: &str,
    provider: &str,
    remote: &str,
    playlist_id: &str,
) -> Fallible {
    sql.prepare_cached(
        "INSERT INTO mirror_playlists (owner,provider,remote,playlist_id) VALUES (?1,?2,?3,?4) \
         ON CONFLICT(owner,remote) DO UPDATE SET playlist_id=excluded.playlist_id",
    )
    .map_err(query_error)?
    .execute(params![owner, provider, remote, playlist_id])
    .map_err(query_error)?;
    Ok(())
}

pub(crate) fn remove_playlist(sql: &Connection, owner: &str, remote: &str) -> Fallible {
    sql.prepare_cached("DELETE FROM mirror_playlists WHERE owner=?1 AND remote=?2")
        .map_err(query_error)?
        .execute(params![owner, remote])
        .map_err(query_error)?;
    Ok(())
}

pub(crate) fn forget_user(sql: &Connection, owner: &str) -> Fallible {
    for table in ["mirror_stars", "mirror_playlists"] {
        sql.prepare_cached(&format!("DELETE FROM {table} WHERE owner=?1"))
            .map_err(query_error)?
            .execute(params![owner])
            .map_err(query_error)?;
    }
    Ok(())
}
