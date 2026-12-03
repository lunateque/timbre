//! Global and per-user concurrency permit pools for direct streams and transcodes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use timbre_kernel::{Ctx, Fallible, Level, LogValue};

use crate::failures::StreamFailure;
use crate::log_events;

/// Typed key separating authenticated principals from unauthenticated calls so
/// an account named `"anonymous"` never shares a bucket with anonymous traffic.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PermitKey {
    User(String),
    Anonymous,
}

#[derive(Default)]
struct PoolState {
    global: usize,
    by_user: HashMap<PermitKey, usize>,
}

/// Concurrency cap pool enforcing both global and per-user limits.
pub(crate) struct PermitPool {
    pool_name: &'static str,
    global_cap: usize,
    per_user_cap: usize,
    state: Mutex<PoolState>,
}

impl PermitPool {
    pub(crate) fn new(
        pool_name: &'static str,
        global_cap: usize,
        per_user_cap: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            pool_name,
            global_cap,
            per_user_cap,
            state: Mutex::new(PoolState::default()),
        })
    }

    /// Acquire one slot for `key`, logging `stream.overloaded` and failing
    /// immediately with `503 stream.overloaded` when a cap is reached.
    pub(crate) fn acquire(
        self: &Arc<Self>,
        ctx: &Ctx,
        key: &PermitKey,
    ) -> Fallible<Arc<PermitGuard>> {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let current_user = guard.by_user.get(key).copied().unwrap_or(0);
        if guard.global >= self.global_cap {
            drop(guard);
            log_overloaded(ctx, self.pool_name, "global", self.global_cap, key);
            return Err(StreamFailure::Overloaded.boxed());
        }
        if current_user >= self.per_user_cap {
            drop(guard);
            log_overloaded(ctx, self.pool_name, "user", self.per_user_cap, key);
            return Err(StreamFailure::Overloaded.boxed());
        }
        guard.global += 1;
        guard
            .by_user
            .insert(key.clone(), current_user.saturating_add(1));
        drop(guard);
        Ok(Arc::new(PermitGuard {
            pool: Arc::clone(self),
            key: key.clone(),
        }))
    }

    fn release(&self, key: &PermitKey) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.global = guard.global.saturating_sub(1);
        if let Some(count) = guard.by_user.get_mut(key) {
            if *count <= 1 {
                guard.by_user.remove(key);
            } else {
                *count -= 1;
            }
        }
    }
}

/// RAII token releasing its concurrency slot when the last `Arc` drops.
pub(crate) struct PermitGuard {
    pool: Arc<PermitPool>,
    key: PermitKey,
}

impl Drop for PermitGuard {
    fn drop(&mut self) {
        self.pool.release(&self.key);
    }
}

/// Typed permit key extracted from `ctx`.
pub(crate) fn permit_key(ctx: &Ctx) -> PermitKey {
    match ctx.principal() {
        Some(p) => PermitKey::User(p.user().as_str().to_owned()),
        None => PermitKey::Anonymous,
    }
}

/// Optional authenticated canonical username for structured logs.
pub(crate) fn principal_user(ctx: &Ctx) -> Option<String> {
    ctx.principal().map(|p| p.user().as_str().to_owned())
}

fn log_overloaded(
    ctx: &Ctx,
    pool: &'static str,
    scope: &'static str,
    limit: usize,
    key: &PermitKey,
) {
    let limit_u64 = u64::try_from(limit).unwrap_or(u64::MAX);
    let mut fields: Vec<(&'static str, &dyn LogValue)> =
        vec![("pool", &pool), ("scope", &scope), ("limit", &limit_u64)];
    if let PermitKey::User(user) = key {
        fields.push(("user", user));
    }
    ctx.log(Level::Warn, &log_events::OVERLOADED, &fields);
}
