//! Std-only async single-flight deduplicator with detached leader execution.
//!
//! Leaders run on `ctx.spawn(...)` so a single HTTP caller disconnecting never
//! cancels the upstream request for concurrent followers waiting on the same
//! key.

use crate::failures::ProvidersFailure;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::hash::Hash;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};
use timbre_kernel::{BoxFuture, Ctx, Failure, FailureCode, Fallible};

/// Cloneable wrapper preserving an exact [`Failure`] across single-flight waiters.
#[derive(Clone)]
struct SharedFailure(Arc<dyn Failure>);

impl fmt::Debug for SharedFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl Failure for SharedFailure {
    fn code(&self) -> FailureCode {
        self.0.code()
    }

    fn status(&self) -> u16 {
        self.0.status()
    }

    fn public_message(&self) -> &str {
        self.0.public_message()
    }
}

struct FlightState<V> {
    outcome: Option<Result<V, SharedFailure>>,
    wakers: Vec<Waker>,
}

struct FlightSlot<V> {
    state: Mutex<FlightState<V>>,
}

impl<V> FlightSlot<V> {
    fn new() -> Self {
        Self {
            state: Mutex::new(FlightState {
                outcome: None,
                wakers: Vec::new(),
            }),
        }
    }

    fn finish(&self, outcome: Result<V, SharedFailure>) {
        let wakers = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.outcome.is_none() {
                guard.outcome = Some(outcome);
            }
            std::mem::take(&mut guard.wakers)
        };
        for waker in wakers {
            waker.wake();
        }
    }
}

struct FlightWait<V> {
    slot: Arc<FlightSlot<V>>,
}

impl<V: Clone + Send> Future for FlightWait<V> {
    type Output = Fallible<V>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self
            .slot
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(result) = &guard.outcome {
            return Poll::Ready(match result {
                Ok(val) => Ok(val.clone()),
                Err(err) => Err(Box::new(err.clone())),
            });
        }
        guard.wakers.push(cx.waker().clone());
        Poll::Pending
    }
}

struct CleanupGuard<K: Eq + Hash + Clone + Send + Sync + 'static, V: Send + Sync + 'static> {
    map: Arc<Mutex<HashMap<K, Arc<FlightSlot<V>>>>>,
    key: K,
    slot: Arc<FlightSlot<V>>,
    completed: bool,
}

impl<K: Eq + Hash + Clone + Send + Sync + 'static, V: Send + Sync + 'static> Drop
    for CleanupGuard<K, V>
{
    fn drop(&mut self) {
        if !self.completed {
            self.map
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.key);
            let err: Arc<dyn Failure> = Arc::from(
                ProvidersFailure::Internal(
                    "single-flight leader terminated unexpectedly".to_owned(),
                )
                .boxed(),
            );
            self.slot.finish(Err(SharedFailure(err)));
        }
    }
}

/// Coalesces concurrent async operations by `K` onto one detached leader task.
pub(crate) struct SingleFlight<K, V> {
    inflight: Arc<Mutex<HashMap<K, Arc<FlightSlot<V>>>>>,
}

impl<K, V> Default for SingleFlight<K, V> {
    fn default() -> Self {
        Self {
            inflight: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl<K, V> SingleFlight<K, V>
where
    K: Eq + Hash + Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    /// Run `make_future` once for `key`, spawning it onto `ctx`'s runtime so
    /// caller cancellation does not abort concurrent waiters.
    pub(crate) fn run<F>(&self, ctx: &Ctx, key: K, make_future: F) -> BoxFuture<Fallible<V>>
    where
        F: FnOnce() -> BoxFuture<Fallible<V>>,
    {
        let mut map = self.inflight.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = map.get(&key) {
            let slot = Arc::clone(existing);
            drop(map);
            return Box::pin(FlightWait { slot });
        }
        let slot = Arc::new(FlightSlot::new());
        map.insert(key.clone(), Arc::clone(&slot));
        drop(map);

        let fut = make_future();
        let map_ref = Arc::clone(&self.inflight);
        let slot_for_leader = Arc::clone(&slot);
        ctx.spawn(Box::pin(async move {
            let mut guard = CleanupGuard {
                map: Arc::clone(&map_ref),
                key: key.clone(),
                slot: Arc::clone(&slot_for_leader),
                completed: false,
            };
            let result = fut.await;
            map_ref
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&key);
            guard.completed = true;
            slot_for_leader.finish(result.map_err(|err| SharedFailure(Arc::from(err))));
        }));

        Box::pin(FlightWait { slot })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use timbre_edge_runtime::TokioRuntime;
    use timbre_kernel::{LogFilter, Logger, Registry, Runtime};

    #[test]
    fn coalesces_concurrent_callers_and_survives_initiator_drop() {
        TokioRuntime::block_on(async {
            let runtime = TokioRuntime::current();
            let kernel = Registry::new().finish(
                Logger::stdout(LogFilter::default()),
                runtime as Arc<dyn Runtime>,
            );
            let ctx = Ctx::root(&kernel);
            let flight = SingleFlight::<String, u64>::default();
            let executions = Arc::new(AtomicUsize::new(0));

            let exec1 = Arc::clone(&executions);
            let first = flight.run(&ctx, "k".to_owned(), move || {
                Box::pin(async move {
                    exec1.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(40));
                    Ok(77)
                })
            });
            let exec2 = Arc::clone(&executions);
            let second = flight.run(&ctx, "k".to_owned(), move || {
                Box::pin(async move {
                    exec2.fetch_add(1, Ordering::SeqCst);
                    Ok(99)
                })
            });

            // Drop the initiating caller before completion; follower still wins.
            drop(first);
            let value = second.await.expect("follower must still receive result");
            assert_eq!(value, 77);
            assert_eq!(executions.load(Ordering::SeqCst), 1);
        })
        .expect("tokio");
    }
}
