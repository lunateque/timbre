//! Removable legacy Subsonic compatibility module: encrypted at-rest device
//! secret copies, `Password` and MD5 token credential verification, XML 1.0
//! rendering (`SubsonicXml`), and legacy `search2`, `getAlbumList`, and
//! `getStarred` routes.

#![warn(missing_docs)]

mod album_list;
mod config;
pub mod failures;
#[cfg(feature = "fuzzing")]
pub mod fuzzing;
mod keyfile;
pub mod log_events;
mod provider;
mod routes;
mod signals;
mod store;
mod xml;
mod xml_items;
mod xml_lists;
mod xml_ops;

#[cfg(test)]
mod tests;

use crate::config::Settings;
use crate::failures::LegacyFailure;
use crate::keyfile::{KeyStore, LoadedKey};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use timbre_edge_subsonic::{LEGACY_TOKEN_SCHEME, LISTEN, SubsonicXml};
use timbre_kernel::credential::CredentialKind;
use timbre_kernel::signals::{DeviceIssued, DeviceRevoked, UserAdded, UserRemoved};
use timbre_kernel::{Ctx, Fallible, Port, Registry};

/// Maximum number of undecryptable device ids remembered in memory so log
/// deduplication stays bounded even under large key rotations.
const MAX_UNDECRYPTABLE_TRACKED: usize = 4096;

#[derive(Default)]
pub(crate) struct LegacyModule {
    settings: OnceLock<Settings>,
    key_store: KeyStore,
    undecryptable: Mutex<HashSet<String>>,
    #[cfg(test)]
    work: provider::Work,
}

impl Port for LegacyModule {}

impl LegacyModule {
    fn settings(&self) -> Fallible<&Settings> {
        self.settings
            .get()
            .ok_or_else(|| LegacyFailure::NotConfigured.boxed())
    }

    pub(crate) fn append_album_version(&self) -> bool {
        self.settings
            .get()
            .is_some_and(|settings| settings.append_album_version)
    }

    pub(crate) fn key(&self, ctx: &Ctx) -> Fallible<LoadedKey> {
        let settings = self.settings()?;
        self.key_store.get_or_load(ctx, &settings.key_file)
    }

    /// Record `device_id` as undecryptable and return `true` only on the first
    /// occurrence so `subsonic_legacy.copy_undecryptable` logs at most once per
    /// device id.
    pub(crate) fn note_undecryptable(&self, device_id: &str) -> bool {
        let mut guard = self
            .undecryptable
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if guard.contains(device_id) || guard.len() >= MAX_UNDECRYPTABLE_TRACKED {
            return false;
        }
        guard.insert(device_id.to_owned())
    }

    pub(crate) fn forget_undecryptable(&self, device_id: &str) {
        let mut guard = self
            .undecryptable
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.remove(device_id);
    }

    #[cfg(test)]
    pub(crate) fn work(&self) -> &provider::Work {
        &self.work
    }

    #[cfg(test)]
    pub(crate) fn clear_cached_key(&self) {
        self.key_store.clear_for_test();
    }
}

pub(crate) trait LegacyState: Port {
    fn module(&self) -> &LegacyModule;
}

impl LegacyState for LegacyModule {
    fn module(&self) -> &LegacyModule {
        self
    }
}

pub(crate) fn state(ctx: &Ctx) -> Fallible<Arc<dyn LegacyState>> {
    ctx.ports()
        .get::<dyn LegacyState>()
        .ok_or_else(|| LegacyFailure::NotConfigured.boxed())
}

fn configure(ctx: &Ctx) -> Fallible {
    let holder = state(ctx)?;
    let _ = holder.module().settings.set(Settings::load(ctx)?);
    Ok(())
}

/// Register legacy Subsonic credential providers, XML rendering, encrypted
/// secret lifecycle handlers, SQLite migration, and legacy HTTP routes.
///
/// # Errors
///
/// Returns a registration failure when a port, credential kind, permission,
/// migration, or route collides with an existing registration.
pub fn register(registry: &mut Registry) -> Fallible {
    let module = Arc::new(LegacyModule::default());
    registry.config_check(configure);
    registry.provide::<dyn LegacyState>(module.clone())?;
    registry.provide::<dyn SubsonicXml>(Arc::new(xml::XmlRenderer))?;
    registry.credential_provider(CredentialKind::Password, module.clone())?;
    registry.credential_provider(CredentialKind::Scheme(LEGACY_TOKEN_SCHEME), module)?;
    registry.migration("subsonic_legacy", 1, include_str!("schema.sql"))?;
    registry.on::<DeviceIssued>(signals::device_issued);
    registry.on::<DeviceRevoked>(signals::device_revoked);
    registry.on::<UserRemoved>(signals::user_removed);
    registry.on::<UserAdded>(signals::user_added);
    if !registry.has_permission(LISTEN) {
        registry.permission(LISTEN, "Access the OpenSubsonic API")?;
    }
    routes::register(registry)
}
