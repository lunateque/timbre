//! An async concurrency cap with a bounded first-come-first-served queue.
//!
//! [`Permits`] lets `capacity` holders run at once and parks up to
//! `max_waiting` more for at most `max_wait` each; a caller arriving with the
//! queue full is turned away at once, so real overload stays a fast `503`
//! while a burst from one client waits its turn.

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

/// A cap on concurrent holders with a bounded, time-limited wait queue.
#[derive(Clone)]
pub struct Permits {
    shared: Arc<Shared>,
}

struct Shared {
    capacity: usize,
    max_waiting: usize,
    max_wait: Duration,
    state: Mutex<State>,
    queue_changed: Condvar,
}

struct Waiter {
    ticket: u64,
    deadline: Instant,
    waker: Option<Waker>,
}

#[derive(Default)]
struct State {
    held: usize,
    next_ticket: u64,
    queue: VecDeque<Waiter>,
    granted: HashSet<u64>,
    expired: HashSet<u64>,
    timer_running: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hand a freed slot to the oldest waiter, or return it to the pool.
    fn release(&self) {
        let mut state = self.lock();
        if let Some(waiter) = state.queue.pop_front() {
            state.granted.insert(waiter.ticket);
            drop(state);
            if let Some(waker) = waiter.waker {
                waker.wake();
            }
        } else {
            state.held = state.held.saturating_sub(1);
        }
    }

    /// Turn away waiters whose deadline passed. Every waiter gets the same
    /// `max_wait`, so deadlines grow along the queue and only its head needs
    /// watching. The thread exits once the queue is empty.
    fn expire_waiters(&self) {
        let mut state = self.lock();
        loop {
            let now = Instant::now();
            while state.queue.front().is_some_and(|w| w.deadline <= now) {
                if let Some(waiter) = state.queue.pop_front() {
                    state.expired.insert(waiter.ticket);
                    if let Some(waker) = waiter.waker {
                        waker.wake();
                    }
                }
            }
            let Some(next) = state.queue.front().map(|w| w.deadline) else {
                state.timer_running = false;
                return;
            };
            state = self
                .queue_changed
                .wait_timeout(state, next.saturating_duration_since(now))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Permits {
    /// At most `capacity` (at least one) concurrent holders and at most
    /// `max_waiting` callers parked behind them, each for at most `max_wait`.
    #[must_use]
    pub fn new(capacity: usize, max_waiting: usize, max_wait: Duration) -> Self {
        Self {
            shared: Arc::new(Shared {
                capacity: capacity.max(1),
                max_waiting,
                max_wait,
                state: Mutex::new(State::default()),
                queue_changed: Condvar::new(),
            }),
        }
    }

    /// Take a slot now, queue for one, or resolve to `None` when the queue
    /// is full or the wait runs out. Dropping the future gives up its place.
    #[must_use]
    pub fn acquire(&self) -> Acquire {
        let shared = Arc::clone(&self.shared);
        let mut guard = shared.lock();
        let stage = if guard.held < shared.capacity && guard.queue.is_empty() {
            guard.held += 1;
            Stage::Ready
        } else if guard.queue.len() < shared.max_waiting {
            let ticket = guard.next_ticket;
            guard.next_ticket = guard.next_ticket.wrapping_add(1);
            guard.queue.push_back(Waiter {
                ticket,
                deadline: Instant::now() + shared.max_wait,
                waker: None,
            });
            if !guard.timer_running {
                let timer = Arc::clone(&shared);
                guard.timer_running = std::thread::Builder::new()
                    .name("permits-timer".to_owned())
                    .spawn(move || timer.expire_waiters())
                    .is_ok();
            }
            Stage::Queued(ticket)
        } else {
            Stage::Refused
        };
        drop(guard);
        Acquire { shared, stage }
    }
}

/// A held slot, returned to [`Permits`] on drop.
pub struct Permit {
    shared: Arc<Shared>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.shared.release();
    }
}

enum Stage {
    Ready,
    Queued(u64),
    Refused,
    Done,
}

/// Future returned by [`Permits::acquire`].
pub struct Acquire {
    shared: Arc<Shared>,
    stage: Stage,
}

impl Future for Acquire {
    type Output = Option<Permit>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Permit>> {
        let this = self.get_mut();
        match this.stage {
            Stage::Ready => {}
            Stage::Refused | Stage::Done => {
                this.stage = Stage::Done;
                return Poll::Ready(None);
            }
            Stage::Queued(ticket) => {
                let mut state = this.shared.lock();
                if state.expired.remove(&ticket) {
                    this.stage = Stage::Done;
                    return Poll::Ready(None);
                }
                if !state.granted.remove(&ticket) {
                    if let Some(waiter) = state.queue.iter_mut().find(|w| w.ticket == ticket) {
                        waiter.waker = Some(cx.waker().clone());
                    }
                    return Poll::Pending;
                }
            }
        }
        this.stage = Stage::Done;
        Poll::Ready(Some(Permit {
            shared: Arc::clone(&this.shared),
        }))
    }
}

impl Drop for Acquire {
    fn drop(&mut self) {
        match self.stage {
            Stage::Ready => self.shared.release(),
            Stage::Queued(ticket) => {
                let mut state = self.shared.lock();
                if state.granted.remove(&ticket) {
                    drop(state);
                    self.shared.release();
                } else if !state.expired.remove(&ticket) {
                    state.queue.retain(|w| w.ticket != ticket);
                }
            }
            Stage::Refused | Stage::Done => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_on;

    const LONG: Duration = Duration::from_secs(60);

    fn poll_once(acquire: &mut Acquire) -> Poll<Option<Permit>> {
        Pin::new(acquire).poll(&mut Context::from_waker(Waker::noop()))
    }

    #[test]
    fn waiters_past_capacity_are_served_in_arrival_order() {
        let permits = Permits::new(1, 8, LONG);
        let held = block_on(permits.acquire());
        assert!(held.is_some());
        let mut first = permits.acquire();
        let mut second = permits.acquire();
        assert!(poll_once(&mut second).is_pending());
        assert!(poll_once(&mut first).is_pending());

        drop(held);
        assert!(poll_once(&mut second).is_pending());
        let Poll::Ready(Some(served)) = poll_once(&mut first) else {
            panic!("the oldest waiter takes the freed slot");
        };
        drop(served);
        assert!(matches!(poll_once(&mut second), Poll::Ready(Some(_))));
    }

    #[test]
    fn a_parked_waiter_wakes_when_a_holder_finishes() {
        let permits = Permits::new(1, 1, LONG);
        let held = block_on(permits.acquire());
        let pending = permits.acquire();
        let waiter = std::thread::spawn(move || block_on(pending).is_some());
        std::thread::sleep(Duration::from_millis(20));
        drop(held);
        assert!(waiter.join().unwrap_or(false));
    }

    #[test]
    fn a_full_queue_refuses_at_once_and_frees_up_as_waiters_leave() {
        let permits = Permits::new(1, 1, LONG);
        let held = block_on(permits.acquire());
        assert!(held.is_some());
        let queued = permits.acquire();
        assert!(block_on(permits.acquire()).is_none());

        drop(queued);
        let requeued = permits.acquire();
        drop(held);
        assert!(block_on(requeued).is_some());
        assert!(block_on(permits.acquire()).is_some());
    }

    #[test]
    fn a_waiter_dropped_after_its_grant_passes_the_slot_on() {
        let permits = Permits::new(1, 2, LONG);
        let held = block_on(permits.acquire());
        let abandoned = permits.acquire();
        let next = permits.acquire();
        drop(held);
        drop(abandoned);
        assert!(block_on(next).is_some());
    }

    #[test]
    fn a_waiter_gives_up_after_max_wait_and_its_place_is_freed() {
        let permits = Permits::new(1, 1, Duration::from_millis(50));
        let held = block_on(permits.acquire());
        let started = Instant::now();
        assert!(block_on(permits.acquire()).is_none());
        assert!(started.elapsed() >= Duration::from_millis(50));

        let next = permits.acquire();
        drop(held);
        assert!(block_on(next).is_some());
    }
}
