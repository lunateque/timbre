//! What other modules may read about accounts: the [`Directory`] port.

use crate::config::shared_db;
use crate::failures::AuthFailure;
use crate::log_events::{DEVICE_REVOKED, INVALID_STORED_NAME, LOOKUP_FAILED};
use crate::{Auth, devices, store};
use timbre_edge_sqlite::rusqlite::Connection;
use timbre_kernel::clock::from_unix_millis;
use timbre_kernel::directory::{DeviceControl, Directory, DirectoryDevice, DirectoryUser};
use timbre_kernel::identity::UserName;
use timbre_kernel::signals::DeviceRevoked;
use timbre_kernel::{Ctx, Fallible, Page, PageRequest, log, page::Window};

impl Directory for Auth {
    fn users(&self, ctx: &Ctx, page: PageRequest<'_>) -> Fallible<Page<DirectoryUser>> {
        let window = Window::new(page)?;
        read(ctx, |sql| {
            let Page { items, next } = window.page(store::users_page(sql, window)?);
            let mut users = Vec::with_capacity(items.len());
            for row in items {
                if let Some(user) = self.shown(ctx, sql, &row)? {
                    users.push(user);
                }
            }
            Ok(Page { items: users, next })
        })
    }

    fn user(&self, ctx: &Ctx, name: &UserName) -> Fallible<Option<DirectoryUser>> {
        read(ctx, |sql| match store::user_by_name(sql, name)? {
            Some(row) => self.shown(ctx, sql, &row),
            None => Ok(None),
        })
    }

    fn devices(
        &self,
        ctx: &Ctx,
        user: &UserName,
        page: PageRequest<'_>,
    ) -> Fallible<Page<DirectoryDevice>> {
        let window = Window::new(page)?;
        read(ctx, |sql| {
            let owner = store::require_user(sql, user)?;
            let Page { items, next } = window.page(devices::of_user(sql, owner.id, window)?);
            Ok(Page {
                items: items.into_iter().map(listed).collect(),
                next,
            })
        })
    }

    fn owner_of_device(&self, ctx: &Ctx, device: &str) -> Fallible<Option<UserName>> {
        read(ctx, |sql| {
            let Some(row) = devices::by_id(sql, device)? else {
                return Ok(None);
            };
            Ok(self.stored_name(ctx, &row.user))
        })
    }

    fn device(&self, ctx: &Ctx, device: &str) -> Fallible<Option<DirectoryDevice>> {
        read(ctx, |sql| Ok(devices::by_id(sql, device)?.map(listed)))
    }
}

impl DeviceControl for Auth {
    fn revoke_device(&self, ctx: &Ctx, user: &UserName, device_id: &str) -> Fallible {
        let Some(principal) = ctx.principal() else {
            return Err(AuthFailure::Forbidden.boxed());
        };
        if principal.user() != user && !principal.has(crate::ADMIN) {
            return Err(AuthFailure::Forbidden.boxed());
        }
        if !timbre_kernel::text::is_valid_id(device_id, 64) {
            let preview: String = device_id.chars().take(64).collect();
            log!(
                ctx,
                warn,
                LOOKUP_FAILED,
                code = crate::failures::NOT_FOUND.as_str(),
                value = preview.as_str()
            );
            return Err(AuthFailure::NotFound {
                kind: "device",
                value: preview,
            }
            .boxed());
        }
        let shared = shared_db(ctx)?;
        let device = shared.get(ctx)?.write(|sql| {
            let Some(row) = devices::by_id(sql, device_id)? else {
                log!(
                    ctx,
                    warn,
                    LOOKUP_FAILED,
                    code = crate::failures::NOT_FOUND.as_str(),
                    value = device_id
                );
                return Err(AuthFailure::NotFound {
                    kind: "device",
                    value: device_id.to_owned(),
                }
                .boxed());
            };
            if row.user != user.as_str() {
                log!(
                    ctx,
                    warn,
                    LOOKUP_FAILED,
                    code = crate::failures::NOT_FOUND.as_str(),
                    value = device_id
                );
                return Err(AuthFailure::NotFound {
                    kind: "device",
                    value: device_id.to_owned(),
                }
                .boxed());
            }
            devices::delete(sql, device_id)?;
            Ok(row)
        })?;
        ctx.publish(&DeviceRevoked {
            device: device.id.clone(),
            user: user.clone(),
        });
        log!(
            ctx,
            info,
            DEVICE_REVOKED,
            id = device.id.as_str(),
            user = device.user.as_str(),
            label = device.label.as_str(),
        );
        Ok(())
    }
}

fn read<T>(ctx: &Ctx, work: impl FnOnce(&Connection) -> Fallible<T>) -> Fallible<T> {
    let shared = shared_db(ctx)?;
    shared.get(ctx)?.read(work)
}

impl Auth {
    fn stored_name(&self, ctx: &Ctx, text: &str) -> Option<UserName> {
        if let Ok(name) = UserName::normalize(text)
            && name.as_str() == text
        {
            return Some(name);
        }
        let first = {
            let mut seen = self
                .bad_users
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            !seen.contains(text) && seen.insert(text.to_owned())
        };
        if first {
            log!(ctx, warn, INVALID_STORED_NAME, user = text);
        }
        None
    }

    fn shown(
        &self,
        ctx: &Ctx,
        sql: &Connection,
        row: &store::UserRow,
    ) -> Fallible<Option<DirectoryUser>> {
        let Some(name) = self.stored_name(ctx, &row.name) else {
            return Ok(None);
        };
        let stored = store::permissions_of(sql, row.id)?;
        Ok(Some(DirectoryUser {
            name,
            admin: row.admin,
            permissions: crate::effective(ctx, row.admin, &stored),
            created: from_unix_millis(row.created),
        }))
    }
}

/// A stored device as the port shows it: never the digest, never a secret.
fn listed(row: devices::DeviceRow) -> DirectoryDevice {
    DirectoryDevice {
        id: row.id,
        key_prefix: row.prefix,
        label: row.label,
        created: from_unix_millis(row.created),
        last_used: row.last_used.map(from_unix_millis),
        last_client: row.last_client,
        expires: row.expires.map(from_unix_millis),
        stream: row.stream,
    }
}
