use super::{Kernel, Registry};
use crate::{Ctx, Fallible, Permission};
use std::sync::Arc;

impl Registry {
    /// Register a startup check that reads this module's runtime settings.
    pub fn config_check(&mut self, check: fn(&Ctx) -> Fallible) {
        self.config_checks.push(check);
    }

    /// Whether `permission` was already declared on this registry.
    #[must_use]
    pub fn has_permission(&self, permission: Permission) -> bool {
        self.permissions
            .iter()
            .any(|entry| entry.permission == permission)
    }
}

impl Kernel {
    /// Check module settings after resources are installed and before dispatch.
    /// The host calls this once, before starting handlers or jobs.
    ///
    /// # Errors
    ///
    /// Returns the first failed check in registration order.
    pub fn check_config(self: &Arc<Self>) -> Fallible {
        let ctx = Ctx::root(self);
        for check in &self.config_checks {
            check(&ctx)?;
        }
        Ok(())
    }
}
