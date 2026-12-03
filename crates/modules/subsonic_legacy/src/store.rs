//! SQLite persistence for encrypted legacy device secret copies.

use timbre_edge_sqlite::failures::query_error;
use timbre_edge_sqlite::rusqlite::{Connection, params};
use timbre_kernel::Fallible;
use timbre_kernel::identity::UserName;

/// One encrypted device secret row loaded for verification.
pub(crate) struct StoredSecret {
    pub(crate) device_id: String,
    pub(crate) key_prefix: String,
    pub(crate) ciphertext: Vec<u8>,
}

/// Insert or replace the encrypted secret copy for `device_id`.
pub(crate) fn upsert_secret(
    sql: &Connection,
    device_id: &str,
    user_name: &UserName,
    key_prefix: &str,
    issued_at: i64,
    ciphertext: &[u8],
) -> Fallible {
    sql.prepare_cached(
        "INSERT INTO subsonic_legacy_secrets (device_id, user_name, key_prefix, issued_at, ciphertext) \
         VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT(device_id) DO UPDATE SET \
           user_name = excluded.user_name, \
           key_prefix = excluded.key_prefix, \
           issued_at = excluded.issued_at, \
           ciphertext = excluded.ciphertext",
    )
    .map_err(query_error)?
    .execute(params![
        device_id,
        user_name.as_str(),
        key_prefix,
        issued_at,
        ciphertext
    ])
    .map_err(query_error)?;
    Ok(())
}

/// Count stored secret copies for `user_name`.
pub(crate) fn count_for_user(sql: &Connection, user_name: &UserName) -> Fallible<i64> {
    sql.prepare_cached("SELECT count(*) FROM subsonic_legacy_secrets WHERE user_name = ?1")
        .map_err(query_error)?
        .query_row(params![user_name.as_str()], |row| row.get(0))
        .map_err(query_error)
}

/// Delete the encrypted secret copy for `device_id`.
pub(crate) fn delete_device(sql: &Connection, device_id: &str) -> Fallible<usize> {
    sql.prepare_cached("DELETE FROM subsonic_legacy_secrets WHERE device_id = ?1")
        .map_err(query_error)?
        .execute(params![device_id])
        .map_err(query_error)
}

/// Delete all encrypted secret copies belonging to `user_name`, returning the
/// removed device ids so in-memory warning caches can drop them too.
pub(crate) fn delete_user(sql: &Connection, user_name: &UserName) -> Fallible<Vec<String>> {
    let device_ids = sql
        .prepare_cached("SELECT device_id FROM subsonic_legacy_secrets WHERE user_name = ?1")
        .map_err(query_error)?
        .query_map(params![user_name.as_str()], |row| row.get::<_, String>(0))
        .map_err(query_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(query_error)?;
    if !device_ids.is_empty() {
        sql.prepare_cached("DELETE FROM subsonic_legacy_secrets WHERE user_name = ?1")
            .map_err(query_error)?
            .execute(params![user_name.as_str()])
            .map_err(query_error)?;
    }
    Ok(device_ids)
}

/// Load up to `limit` newest encrypted secret rows for `user_name`.
pub(crate) fn secrets_for_user(
    sql: &Connection,
    user_name: &UserName,
    limit: usize,
) -> Fallible<Vec<StoredSecret>> {
    let cap = i64::try_from(limit).unwrap_or(i64::MAX);
    sql.prepare_cached(
        "SELECT device_id, key_prefix, ciphertext \
         FROM subsonic_legacy_secrets \
         WHERE user_name = ?1 \
         ORDER BY issued_at DESC, device_id \
         LIMIT ?2",
    )
    .map_err(query_error)?
    .query_map(params![user_name.as_str(), cap], |row| {
        Ok(StoredSecret {
            device_id: row.get(0)?,
            key_prefix: row.get(1)?,
            ciphertext: row.get(2)?,
        })
    })
    .map_err(query_error)?
    .collect::<Result<Vec<_>, _>>()
    .map_err(query_error)
}
