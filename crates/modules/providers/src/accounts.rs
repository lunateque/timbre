//! Synchronous, memory-only index of linked provider accounts.
//!
//! Loaded from SQLite once at startup and updated strictly after every vault
//! commit or unlink so [`Providers::account_view`](timbre_kernel::providers::Providers::account_view)
//! never touches SQLite or acquires a database lock.

use std::collections::HashMap;
use std::sync::{PoisonError, RwLock};
use timbre_kernel::entity::ProviderId;
use timbre_kernel::identity::UserName;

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
