//! Synchronous, memory-only index of linked provider accounts.
//!
//! Loaded from SQLite once at startup and updated strictly after every vault
//! commit or unlink so [`Providers::account_view`](timbre_kernel::providers::Providers::account_view)
//! never touches SQLite or acquires a database lock.

use crate::failures::ProvidersFailure;
use crate::service::ProvidersCore;
use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};
use timbre_edge_plugin::PluginAccount;
use timbre_kernel::entity::ProviderId;
use timbre_kernel::identity::UserName;
use timbre_kernel::{Ctx, Fallible};

/// Non-secret summary of one user's linked provider account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AccountSummary {
    /// Non-secret display label returned by the provider during linking.
    pub(crate) display: Option<String>,
}

/// Process-local mirror of linked `(user, provider)` accounts.
#[derive(Default)]
pub(crate) struct AccountIndex {
    entries: RwLock<HashMap<(UserName, ProviderId), AccountSummary>>,
}

impl AccountIndex {
    /// Replace the entire index after loading persisted accounts at boot.
    pub(crate) fn replace_all(&self, items: Vec<(UserName, ProviderId, AccountSummary)>) {
        let mut guard = self.entries.write().unwrap_or_else(PoisonError::into_inner);
        guard.clear();
        for (user, provider, summary) in items {
            guard.insert((user, provider), summary);
        }
    }

    /// Record or update a linked account strictly after its vault commit.
    pub(crate) fn upsert(&self, user: UserName, provider: ProviderId, display: Option<String>) {
        self.entries
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((user, provider), AccountSummary { display });
    }

    /// Remove one unlinked account strictly after its vault commit.
    pub(crate) fn remove(&self, user: &UserName, provider: &ProviderId) {
        self.entries
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&(user.clone(), provider.clone()));
    }

    /// Remove every linked account belonging to `user` (`UserRemoved`).
    pub(crate) fn remove_user(&self, user: &UserName) {
        self.entries
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(owner, _), _| owner != user);
    }

    /// Check whether `user` has a linked account for `provider`.
    pub(crate) fn is_linked(&self, user: &UserName, provider: &ProviderId) -> bool {
        self.entries
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&(user.clone(), provider.clone()))
    }

    /// Return the non-secret summary for `(user, provider)` if linked.
    pub(crate) fn get(&self, user: &UserName, provider: &ProviderId) -> Option<AccountSummary> {
        self.entries
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(user.clone(), provider.clone()))
            .cloned()
    }
}

impl ProvidersCore {
    /// Decrypt `(user, provider)`'s optional credential on the blocking pool.
    pub(crate) async fn load_account_for(
        self: &Arc<Self>,
        ctx: &Ctx,
        user: &UserName,
        provider: &ProviderId,
    ) -> Fallible<Option<PluginAccount>> {
        let key_path = self.settings()?.key_file.clone();
        let core = Arc::clone(self);
        let user_c = user.clone();
        let prov_c = provider.clone();
        let work_ctx = ctx.clone();
        ctx.blocking(move || {
            core.vault
                .load_credential(&work_ctx, &key_path, &user_c, &prov_c)
        })
        .await?
    }

    /// Load `(user, provider)`'s credential and fail with `409 providers.relink_required`
    /// when the provider requires a linked account and the user has none.
    pub(crate) async fn require_account_if_needed(
        self: &Arc<Self>,
        ctx: &Ctx,
        user: &UserName,
        provider: &ProviderId,
    ) -> Fallible<Option<PluginAccount>> {
        let Some(requires_account) = self.supervisor.requires_account(provider) else {
            return Err(ProvidersFailure::UnknownProvider(provider.as_str().to_owned()).boxed());
        };
        let account = self.load_account_for(ctx, user, provider).await?;
        if requires_account && account.is_none() {
            return Err(ProvidersFailure::RelinkRequired(provider.as_str().to_owned()).boxed());
        }
        Ok(account)
    }
}
