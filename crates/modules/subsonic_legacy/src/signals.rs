//! Signal handlers keeping encrypted device secret copies aligned with `auth`.

use crate::config::shared_db;
use crate::failures::LegacyFailure;
use crate::provider::{MAX_DEVICE_PAGES, MAX_USER_DEVICES};
use crate::{log_events, store};
use std::collections::HashMap;
use std::time::SystemTime;
use timbre_edge_crypto::seal;
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::clock::now_unix_millis;
use timbre_kernel::directory::Directory;
use timbre_kernel::identity::UserName;
use timbre_kernel::signals::{DeviceIssued, DeviceRevoked, UserAdded, UserRemoved};
use timbre_kernel::{Ctx, Cursor, Fallible, MAX_PAGE_LIMIT, PageRequest, log};

/// Build the AEAD associated data binding a ciphertext to `(user, device, prefix)`
/// with explicit length prefixes so every field boundary is unambiguous.
pub(crate) fn secret_aad(user: &UserName, device_id: &str, key_prefix: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(32 + user.as_str().len() + device_id.len() + key_prefix.len());
    aad.extend_from_slice(b"subsonic_legacy:v1");
    for field in [
        user.as_str().as_bytes(),
        device_id.as_bytes(),
        key_prefix.as_bytes(),
    ] {
        let len = u32::try_from(field.len()).unwrap_or(u32::MAX);
        aad.extend_from_slice(&len.to_be_bytes());
        aad.extend_from_slice(field);
    }
    aad
}

enum StoreOutcome {
    Stored,
    AtCap(i64),
}

/// Seal and store the newly issued device secret, enforcing `MAX_USER_DEVICES`.
///
/// Reissuing an already stored device updates its ciphertext in place even when
/// the user is at the cap. Adding a new device at the cap first reclaims any
/// revoked, expired, or prefix-mismatched copies via `Directory` (outside the
/// SQLite write lock); if the user still holds `MAX_USER_DEVICES` active copies,
/// the new copy is refused rather than silently locking out older devices.
///
/// If key loading or sealing fails (for example during a `device reissue`),
/// any previous stored secret for `signal.device` is deleted best-effort so a
/// failed rotation fails closed instead of leaving the old secret active.
pub(crate) fn device_issued(ctx: &Ctx, signal: &DeviceIssued) -> Fallible {
    let holder = crate::state(ctx)?;
    let sealed = holder.module().key(ctx).and_then(|loaded| {
        let aad = secret_aad(&signal.user, &signal.device, &signal.key_prefix);
        seal(&loaded.key, &aad, signal.secret.expose().as_bytes())
    });
    let ciphertext = match sealed {
        Ok(blob) => blob,
        Err(error) => {
            if let Ok(shared) = shared_db(ctx)
                && let Ok(db) = shared.get(ctx)
            {
                let _ = db.write(|sql| store::delete_device(sql, &signal.device));
            }
            return Err(error);
        }
    };
    let issued_at = now_unix_millis();
    let shared = shared_db(ctx)?;
    let mut outcome = try_store_bounded(&shared, ctx, signal, issued_at, &ciphertext, &[])?;

    if let StoreOutcome::AtCap(_) = outcome {
        // Reclaim expired or offline-revoked rows outside any SQLite write lock
        // because `Directory` reads from the same shared database.
        let stale = collect_stale_devices(ctx, &shared, &signal.user, &signal.device)?;
        if !stale.is_empty() {
            outcome = try_store_bounded(&shared, ctx, signal, issued_at, &ciphertext, &stale)?;
            for device_id in &stale {
                holder.module().forget_undecryptable(device_id);
            }
        }
    }

    match outcome {
        StoreOutcome::Stored => {
            holder.module().forget_undecryptable(&signal.device);
            log!(
                ctx,
                info,
                log_events::SECRET_STORED,
                user = signal.user.as_str(),
                device = signal.device.as_str()
            );
            Ok(())
        }
        StoreOutcome::AtCap(stored) => {
            log!(
                ctx,
                warn,
                log_events::DEVICE_CAP_REACHED,
                user = signal.user.as_str(),
                device = signal.device.as_str(),
                stored = stored,
                cap = MAX_USER_DEVICES
            );
            Err(LegacyFailure::DeviceLimitReached.boxed())
        }
    }
}

fn try_store_bounded(
    shared: &SharedDatabase,
    ctx: &Ctx,
    signal: &DeviceIssued,
    issued_at: i64,
    ciphertext: &[u8],
    prune: &[String],
) -> Fallible<StoreOutcome> {
    shared.get(ctx)?.write(|sql| {
        for device_id in prune {
            store::delete_device(sql, device_id)?;
        }
        let existing = store::has_device_for_user(sql, &signal.device, &signal.user)?;
        if !existing {
            let count = store::count_for_user(sql, &signal.user)?;
            if usize::try_from(count).unwrap_or(usize::MAX) >= MAX_USER_DEVICES {
                return Ok(StoreOutcome::AtCap(count));
            }
        }
        store::upsert_secret(
            sql,
            &signal.device,
            &signal.user,
            &signal.key_prefix,
            issued_at,
            ciphertext,
        )?;
        Ok(StoreOutcome::Stored)
    })
}

/// Identify stored rows for `user` that are no longer live in `Directory`
/// (missing, expired, or rotated offline). Returns an empty list if `Directory`
/// is unavailable or pagination does not complete so active rows are never
/// pruned blindly.
fn collect_stale_devices(
    ctx: &Ctx,
    shared: &SharedDatabase,
    user: &UserName,
    incoming_device: &str,
) -> Fallible<Vec<String>> {
    let Some(directory) = ctx.ports().get::<dyn Directory>() else {
        return Ok(Vec::new());
    };
    if directory.user(ctx, user)?.is_none() {
        return Ok(Vec::new());
    }
    let stored = shared
        .get(ctx)?
        .read(|sql| store::device_entries_for_user(sql, user))?;
    if stored.is_empty() {
        return Ok(Vec::new());
    }

    let now = SystemTime::now();
    let mut live_prefixes: HashMap<String, String> = HashMap::new();
    let mut cursor: Option<Cursor> = None;
    let mut completed = false;
    for _ in 0..MAX_DEVICE_PAGES {
        let page = directory.devices(
            ctx,
            user,
            PageRequest {
                limit: MAX_PAGE_LIMIT,
                cursor: cursor.as_ref(),
            },
        )?;
        for dev in page.items {
            if dev.expires.is_none_or(|exp| exp > now) {
                live_prefixes.insert(dev.id, dev.key_prefix);
            }
        }
        if let Some(next) = page.next {
            cursor = Some(next);
        } else {
            completed = true;
            break;
        }
    }
    if !completed {
        return Ok(Vec::new());
    }

    Ok(stored
        .into_iter()
        .filter(|(device_id, prefix)| {
            device_id != incoming_device
                && live_prefixes.get(device_id).map(String::as_str) != Some(prefix.as_str())
        })
        .map(|(device_id, _)| device_id)
        .collect())
}

/// Remove the encrypted copy of a revoked device secret.
pub(crate) fn device_revoked(ctx: &Ctx, signal: &DeviceRevoked) -> Fallible {
    let removed = shared_db(ctx)?
        .get(ctx)?
        .write(|sql| store::delete_device(sql, &signal.device))?;
    if let Ok(holder) = crate::state(ctx) {
        holder.module().forget_undecryptable(&signal.device);
    }
    log!(
        ctx,
        info,
        log_events::SECRET_REMOVED,
        user = signal.user.as_str(),
        device = signal.device.as_str(),
        removed = removed
    );
    Ok(())
}

/// Purge all stored legacy copies belonging to `user`. Runs on both
/// `UserRemoved` and `UserAdded` so a recreated username can never inherit
/// stale rows left by an earlier failed cleanup.
fn purge_user(ctx: &Ctx, user: &UserName, reason: &'static str) -> Fallible {
    let removed_devices = shared_db(ctx)?
        .get(ctx)?
        .write(|sql| store::delete_user(sql, user))?;
    if let Ok(holder) = crate::state(ctx) {
        for device_id in &removed_devices {
            holder.module().forget_undecryptable(device_id);
        }
    }
    log!(
        ctx,
        info,
        log_events::USER_CLEARED,
        user = user.as_str(),
        reason = reason,
        rows = removed_devices.len()
    );
    Ok(())
}

/// Handle `UserRemoved` by purging every stored copy for the removed user.
pub(crate) fn user_removed(ctx: &Ctx, signal: &UserRemoved) -> Fallible {
    purge_user(ctx, &signal.user, "removed")
}

/// Handle `UserAdded` by purging any orphaned copies under the new username.
pub(crate) fn user_added(ctx: &Ctx, signal: &UserAdded) -> Fallible {
    purge_user(ctx, &signal.user, "added")
}
