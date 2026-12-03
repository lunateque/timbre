//! Signal handlers keeping encrypted device secret copies aligned with `auth`.

use crate::config::shared_db;
use crate::provider::MAX_USER_DEVICES;
use crate::{log_events, store};
use timbre_edge_crypto::seal;
use timbre_kernel::clock::now_unix_millis;
use timbre_kernel::identity::UserName;
use timbre_kernel::signals::{DeviceIssued, DeviceRevoked, UserAdded, UserRemoved};
use timbre_kernel::{Ctx, Fallible, log};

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

/// Seal and upsert the newly issued device secret.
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
    let count = shared_db(ctx)?.get(ctx)?.write(|sql| {
        store::upsert_secret(
            sql,
            &signal.device,
            &signal.user,
            &signal.key_prefix,
            issued_at,
            &ciphertext,
        )?;
        store::count_for_user(sql, &signal.user)
    })?;
    holder.module().forget_undecryptable(&signal.device);
    log!(
        ctx,
        info,
        log_events::SECRET_STORED,
        user = signal.user.as_str(),
        device = signal.device.as_str()
    );
    if usize::try_from(count).unwrap_or(usize::MAX) > MAX_USER_DEVICES {
        log!(
            ctx,
            warn,
            log_events::DEVICE_CAP_REACHED,
            user = signal.user.as_str(),
            stored = count,
            cap = MAX_USER_DEVICES
        );
    }
    Ok(())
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
