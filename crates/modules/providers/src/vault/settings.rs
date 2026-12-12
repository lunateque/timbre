//! Operator plugin settings (`providers_secret`, sealed under the `admin`
//! AAD kind) and on/off switches (`providers_plugin_state`).

use super::aad::{SecretKind, build_aad};
use super::{Vault, now_ms, sql_err};
use crate::config::shared_db;
use crate::log_events;
use std::collections::BTreeMap;
use std::path::Path;
use timbre_edge_crypto::{open, seal};
use timbre_edge_sqlite::rusqlite::{OptionalExtension as _, params};
use timbre_kernel::entity::ProviderId;
use timbre_kernel::providers::ConfigChange;
use timbre_kernel::{Ctx, Fallible, Secret, log};

/// What an operator stored for one plugin.
#[derive(Debug, Default)]
pub(crate) struct StoredSettings {
    /// The stored switch; `None` follows `timbre.toml`.
    pub(crate) enabled: Option<bool>,
    /// Decrypted setting values, sorted by key.
    pub(crate) values: Vec<(String, Secret<String>)>,
}

type SecretRow = (String, String, i64, Vec<u8>);
/// A key name with its new `(version, sealed blob)`, or `None` to delete it.
type Write<'a> = (&'a str, Option<(i64, Vec<u8>)>);

fn aad(provider: &str, key: &str, version: u64) -> Vec<u8> {
    build_aad(SecretKind::Admin, "", provider, key, version)
}

impl Vault {
    /// Every stored switch and readable setting. A value that no longer
    /// decrypts (lost or replaced key) is logged and left out.
    pub(crate) fn load_settings(
        &self,
        ctx: &Ctx,
        key_path: &Path,
    ) -> Fallible<BTreeMap<ProviderId, StoredSettings>> {
        let shared = shared_db(ctx)?;
        let db = shared.get(ctx)?;
        let (switches, secrets) = db.read(|sql| {
            let mut stmt = sql
                .prepare("SELECT provider, enabled FROM providers_plugin_state")
                .map_err(|e| sql_err(&e))?;
            let switches = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .map_err(|e| sql_err(&e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| sql_err(&e))?;
            let mut stmt = sql
                .prepare(
                    "SELECT provider, key_name, version, secret_blob FROM providers_secret ORDER BY provider, key_name",
                )
                .map_err(|e| sql_err(&e))?;
            let secrets = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .map_err(|e| sql_err(&e))?
                .collect::<Result<Vec<SecretRow>, _>>()
                .map_err(|e| sql_err(&e))?;
            Ok((switches, secrets))
        })?;
        let mut out: BTreeMap<ProviderId, StoredSettings> = BTreeMap::new();
        for (raw, enabled) in switches {
            if let Ok(provider) = ProviderId::parse(&raw) {
                out.entry(provider).or_default().enabled = Some(enabled != 0);
            }
        }
        if secrets.is_empty() {
            return Ok(out);
        }
        let key = match self.keys.get_for_read(ctx, key_path) {
            Ok(key) => key,
            Err(err) => {
                log!(
                    ctx,
                    warn,
                    log_events::CONFIG_UNREADABLE,
                    reason = err.code().as_str(),
                    values = u64::try_from(secrets.len()).unwrap_or(u64::MAX)
                );
                return Ok(out);
            }
        };
        for (raw, name, version, blob) in secrets {
            let (Ok(provider), Ok(version)) = (ProviderId::parse(&raw), u64::try_from(version))
            else {
                continue;
            };
            let plain = open(&key, &aad(&raw, &name, version), &blob)
                .ok()
                .and_then(|plain| std::str::from_utf8(plain.expose()).ok().map(str::to_owned));
            let Some(text) = plain else {
                log!(
                    ctx,
                    warn,
                    log_events::CONFIG_UNREADABLE,
                    provider = raw.as_str(),
                    key = name.as_str(),
                    reason = "decrypt"
                );
                continue;
            };
            out.entry(provider)
                .or_default()
                .values
                .push((name, Secret::new(text)));
        }
        Ok(out)
    }

    /// Seal and store `changes` for `provider` in one transaction; a change
    /// without a value deletes the stored one.
    pub(crate) fn store_settings(
        &self,
        ctx: &Ctx,
        key_path: &Path,
        provider: &ProviderId,
        changes: &[ConfigChange],
    ) -> Fallible {
        let shared = shared_db(ctx)?;
        let db = shared.get(ctx)?;
        let (has_rows, versions) = db.read(|sql| {
            let has_rows: bool = sql
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM providers_account) OR EXISTS(SELECT 1 FROM providers_secret)",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| sql_err(&e))?;
            let mut versions = Vec::with_capacity(changes.len());
            for change in changes {
                let current: Option<i64> = sql
                    .query_row(
                        "SELECT version FROM providers_secret WHERE provider = ?1 AND key_name = ?2",
                        params![provider.as_str(), change.key],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| sql_err(&e))?;
                versions.push(current.unwrap_or(0));
            }
            Ok((has_rows, versions))
        })?;
        let key = if changes.iter().any(|c| c.value.is_some()) {
            Some(self.keys.get_or_create(ctx, key_path, has_rows)?)
        } else {
            None
        };
        let mut writes: Vec<Write<'_>> = Vec::with_capacity(changes.len());
        for (change, current) in changes.iter().zip(versions) {
            let sealed = match (&change.value, &key) {
                (Some(value), Some(key)) => {
                    let next = current.saturating_add(1);
                    let version = u64::try_from(next).unwrap_or(1);
                    let blob = seal(
                        key,
                        &aad(provider.as_str(), &change.key, version),
                        value.expose().as_bytes(),
                    )?;
                    Some((next, blob))
                }
                _ => None,
            };
            writes.push((change.key.as_str(), sealed));
        }
        let now = now_ms();
        db.write(|tx| {
            for (name, sealed) in &writes {
                match sealed {
                    Some((version, blob)) => tx.execute(
                        "INSERT INTO providers_secret (provider, key_name, version, secret_blob, updated_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(provider, key_name) DO UPDATE SET
                            version = excluded.version,
                            secret_blob = excluded.secret_blob,
                            updated_at_ms = excluded.updated_at_ms",
                        params![provider.as_str(), name, version, blob, now],
                    ),
                    None => tx.execute(
                        "DELETE FROM providers_secret WHERE provider = ?1 AND key_name = ?2",
                        params![provider.as_str(), name],
                    ),
                }
                .map_err(|e| sql_err(&e))?;
            }
            Ok(())
        })
    }

    /// Store the operator's on/off switch for `provider`.
    pub(crate) fn store_enabled(ctx: &Ctx, provider: &ProviderId, enabled: bool) -> Fallible {
        let shared = shared_db(ctx)?;
        let db = shared.get(ctx)?;
        let now = now_ms();
        db.write(|tx| {
            tx.execute(
                "INSERT INTO providers_plugin_state (provider, enabled, updated_at_ms)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(provider) DO UPDATE SET
                    enabled = excluded.enabled,
                    updated_at_ms = excluded.updated_at_ms",
                params![provider.as_str(), i64::from(enabled), now],
            )
            .map_err(|e| sql_err(&e))?;
            Ok(())
        })
    }
}
