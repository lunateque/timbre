//! Live `search3` fan-out over the caller's providers under one time budget.
//!
//! Each provider search runs as a detached task and reports into a shared
//! flight; the request thread waits on the flights until the budget runs
//! out and keeps whatever arrived. Identical concurrent searches share one
//! flight, and a provider with too many unfinished flights is skipped.

use crate::log_events;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};
use timbre_kernel::entity::{Delivery, EntityKind, ProviderId};
use timbre_kernel::identity::UserName;
use timbre_kernel::providers::{ProviderHealth, ProviderItem, Providers, SearchQuery};
use timbre_kernel::{Ctx, log};

/// The whole request waits at most this long for providers.
pub(crate) const BUDGET: Duration = Duration::from_millis(1_500);
/// Unfinished searches one provider may have before it is skipped.
const PER_PROVIDER_FLIGHTS: usize = 4;
/// Deepest remote result a client can page to.
pub(crate) const MAX_REMOTE_WINDOW: usize = 100;
/// A flight older than this no longer counts against its provider's cap
/// and is not joined; a provider that never answers cannot block it forever.
const STALE_FLIGHT: Duration = Duration::from_secs(60);

type Found = Option<Arc<Vec<ProviderItem>>>;

struct Flight {
    started: Instant,
    outcome: Mutex<Option<Found>>,
    done: Condvar,
}

impl Flight {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            outcome: Mutex::new(None),
            done: Condvar::new(),
        }
    }

    fn finish(&self, found: Found) {
        let mut outcome = self.outcome.lock().unwrap_or_else(PoisonError::into_inner);
        *outcome = Some(found);
        self.done.notify_all();
    }

    /// `None` when the deadline passed first; `Some(None)` when the search failed.
    fn wait_until(&self, deadline: Instant) -> Option<Found> {
        let mut outcome = self.outcome.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(found) = outcome.as_ref() {
                return Some(found.clone());
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            if left.is_zero() {
                return None;
            }
            outcome = self
                .done
                .wait_timeout(outcome, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct FlightKey {
    user: String,
    provider: ProviderId,
    query: String,
    limit: usize,
}

#[derive(Default)]
pub(crate) struct LiveSearch {
    flights: Mutex<HashMap<FlightKey, Arc<Flight>>>,
}

/// What one live search returned and how the providers fared.
pub(crate) struct LiveOutcome {
    pub(crate) items: Vec<ProviderItem>,
    pub(crate) providers: usize,
    pub(crate) answered: usize,
    pub(crate) late: usize,
}

impl LiveSearch {
    /// Remote tracks matching `query` across `user`'s usable providers,
    /// in provider id order, windowed by `offset` and `count`.
    pub(crate) fn tracks(
        &self,
        ctx: &Ctx,
        user: &UserName,
        query: &str,
        offset: usize,
        count: usize,
    ) -> LiveOutcome {
        let deadline = Instant::now() + BUDGET;
        let mut outcome = LiveOutcome {
            items: Vec::new(),
            providers: 0,
            answered: 0,
            late: 0,
        };
        let Some(providers) = ctx.ports().get::<dyn Providers>() else {
            return outcome;
        };
        let mut usable: Vec<ProviderId> = providers
            .account_view(user)
            .providers
            .into_iter()
            .filter(|p| {
                matches!(p.health, ProviderHealth::Ready | ProviderHealth::Degraded)
                    && (p.linked || !p.requires_account)
            })
            .map(|p| p.provider)
            .collect();
        usable.sort();
        let limit = offset.saturating_add(count).min(MAX_REMOTE_WINDOW);
        let joined: Vec<Arc<Flight>> = usable
            .into_iter()
            .filter_map(|provider| {
                let key = FlightKey {
                    user: user.as_str().to_owned(),
                    provider,
                    query: query.to_owned(),
                    limit,
                };
                self.join(ctx, &providers, key)
            })
            .collect();
        outcome.providers = joined.len();
        for flight in joined {
            match flight.wait_until(deadline) {
                Some(Some(found)) => {
                    outcome.answered += 1;
                    outcome
                        .items
                        .extend(found.iter().filter(|item| playable_track(item)).cloned());
                }
                Some(None) => {}
                None => outcome.late += 1,
            }
        }
        outcome.items = outcome.items.into_iter().skip(offset).take(count).collect();
        outcome
    }

    fn join(
        &self,
        ctx: &Ctx,
        providers: &Arc<dyn Providers>,
        key: FlightKey,
    ) -> Option<Arc<Flight>> {
        let mut flights = self.flights.lock().unwrap_or_else(PoisonError::into_inner);
        flights.retain(|_, flight| flight.started.elapsed() < STALE_FLIGHT);
        if let Some(flight) = flights.get(&key) {
            return Some(Arc::clone(flight));
        }
        let busy = flights
            .keys()
            .filter(|k| k.provider == key.provider)
            .count();
        if busy >= PER_PROVIDER_FLIGHTS {
            log!(
                ctx,
                warn,
                log_events::LIVE_SEARCH_SKIPPED,
                provider = key.provider.as_str(),
                flights = busy
            );
            return None;
        }
        let flight = Arc::new(Flight::new());
        flights.insert(key.clone(), Arc::clone(&flight));
        drop(flights);
        spawn_search(ctx, Arc::clone(providers), key, Arc::clone(&flight));
        Some(flight)
    }

    fn forget(&self, key: &FlightKey, flight: &Arc<Flight>) {
        let mut flights = self.flights.lock().unwrap_or_else(PoisonError::into_inner);
        if flights.get(key).is_some_and(|f| Arc::ptr_eq(f, flight)) {
            flights.remove(key);
        }
    }
}

fn playable_track(item: &ProviderItem) -> bool {
    item.entity_ref.kind == EntityKind::Track && item.delivery != Delivery::ClientDrm
}

fn spawn_search(ctx: &Ctx, providers: Arc<dyn Providers>, key: FlightKey, flight: Arc<Flight>) {
    let task_ctx = ctx.clone();
    let user = ctx.principal().map(|p| p.user().clone());
    ctx.spawn(Box::pin(async move {
        let found = match user {
            Some(user) => {
                let query = SearchQuery {
                    text: key.query.clone(),
                    kinds: vec![EntityKind::Track],
                };
                match providers
                    .search(&task_ctx, &user, &key.provider, query, key.limit, 0)
                    .await
                {
                    Ok(page) => Some(Arc::new(page.items.items)),
                    Err(failure) => {
                        log!(
                            task_ctx,
                            warn,
                            log_events::LIVE_SEARCH_PROVIDER_FAILED,
                            provider = key.provider.as_str(),
                            code = failure.code().as_str()
                        );
                        None
                    }
                }
            }
            None => None,
        };
        flight.finish(found);
        if let Ok(holder) = crate::support::state(&task_ctx) {
            holder.module().live.forget(&key, &flight);
        }
    }));
}
