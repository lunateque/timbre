//! SQLite queries for `radio_stations`.

use crate::failures::RadioFailure;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use timbre_edge_sqlite::failures::query_error;
use timbre_edge_sqlite::rusqlite::{Connection, OptionalExtension as _, Row, params};
use timbre_kernel::Fallible;
use timbre_kernel::page::Window;
use timbre_kernel::radio::Station;

const COLUMNS: &str = "id,name,stream_url,homepage_url,created_by,created_at,updated_at";

struct StationRow {
    id: String,
    name: String,
    stream_url: String,
    homepage_url: Option<String>,
    created_by: String,
    created_at: i64,
    updated_at: i64,
}

fn map_row(row: &Row<'_>) -> timbre_edge_sqlite::rusqlite::Result<StationRow> {
    Ok(StationRow {
        id: row.get(0)?,
        name: row.get(1)?,
        stream_url: row.get(2)?,
        homepage_url: row.get(3)?,
        created_by: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

fn to_time(ms: i64, id: &str) -> Fallible<SystemTime> {
    let ms = u64::try_from(ms)
        .map_err(|_| RadioFailure::StoredInvalid(format!("negative timestamp on {id}")).boxed())?;
    Ok(UNIX_EPOCH + Duration::from_millis(ms))
}

fn to_station(row: StationRow) -> Fallible<Station> {
    let created_at = to_time(row.created_at, &row.id)?;
    let updated_at = to_time(row.updated_at, &row.id)?;
    Ok(Station {
        id: row.id,
        name: row.name,
        stream_url: row.stream_url,
        homepage_url: row.homepage_url,
        created_by: row.created_by,
        created_at,
        updated_at,
    })
}

/// Milliseconds since the Unix epoch.
pub(crate) fn to_ms(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |elapsed| {
        i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
    })
}

pub(crate) fn by_id(sql: &Connection, id: &str) -> Fallible<Option<Station>> {
    let row = sql
        .prepare_cached(&format!("SELECT {COLUMNS} FROM radio_stations WHERE id=?1"))
        .map_err(query_error)?
        .query_row(params![id], map_row)
        .optional()
        .map_err(query_error)?;
    row.map(to_station).transpose()
}

pub(crate) fn list(sql: &Connection, win: Window) -> Fallible<Vec<Station>> {
    let rows = sql
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM radio_stations ORDER BY name,id LIMIT ?1 OFFSET ?2"
        ))
        .map_err(query_error)?
        .query_map(params![win.limit(), win.skip()], map_row)
        .map_err(query_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(query_error)?;
    rows.into_iter().map(to_station).collect()
}

pub(crate) fn count(sql: &Connection) -> Fallible<usize> {
    let count: i64 = sql
        .prepare_cached("SELECT COUNT(*) FROM radio_stations")
        .map_err(query_error)?
        .query_row([], |row| row.get(0))
        .map_err(query_error)?;
    Ok(usize::try_from(count).unwrap_or(usize::MAX))
}

pub(crate) fn insert(sql: &Connection, station: &Station) -> Fallible {
    sql.prepare_cached(&format!(
        "INSERT INTO radio_stations ({COLUMNS}) VALUES (?1,?2,?3,?4,?5,?6,?7)"
    ))
    .map_err(query_error)?
    .execute(params![
        station.id,
        station.name,
        station.stream_url,
        station.homepage_url,
        station.created_by,
        to_ms(station.created_at),
        to_ms(station.updated_at),
    ])
    .map_err(query_error)?;
    Ok(())
}

pub(crate) fn update(sql: &Connection, station: &Station) -> Fallible {
    sql.prepare_cached(
        "UPDATE radio_stations SET name=?2,stream_url=?3,homepage_url=?4,updated_at=?5 WHERE id=?1",
    )
    .map_err(query_error)?
    .execute(params![
        station.id,
        station.name,
        station.stream_url,
        station.homepage_url,
        to_ms(station.updated_at),
    ])
    .map_err(query_error)?;
    Ok(())
}

/// `true` when a row was deleted.
pub(crate) fn delete(sql: &Connection, id: &str) -> Fallible<bool> {
    let deleted = sql
        .prepare_cached("DELETE FROM radio_stations WHERE id=?1")
        .map_err(query_error)?
        .execute(params![id])
        .map_err(query_error)?;
    Ok(deleted > 0)
}
