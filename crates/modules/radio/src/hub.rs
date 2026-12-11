//! Every playing station and the capacity limits listeners join under.
//!
//! Lock order is always `Hub::stations` before `Live::state`.

use crate::failures::RadioFailure;
use crate::live::{Listener, Live, lock};
use crate::log_events;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use timbre_kernel::{Ctx, log};

/// Capacity limits shared by every station.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub(crate) active_stations: usize,
    pub(crate) per_station: usize,
    pub(crate) total: usize,
    pub(crate) buffer_bytes: usize,
    pub(crate) linger: Duration,
}

/// Every station that currently has an upstream task.
pub(crate) struct Hub {
    limits: Limits,
    stations: Mutex<HashMap<String, Arc<Live>>>,
    listeners: AtomicUsize,
}

/// What [`Hub::join`] found.
pub(crate) struct Joined {
    pub(crate) listener: Listener,
    /// `true` when this join created the station: the caller starts its upstream.
    pub(crate) start: bool,
}

impl Hub {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            limits,
            stations: Mutex::new(HashMap::new()),
            listeners: AtomicUsize::new(0),
        }
    }

    /// Attach a listener to `station`, creating its live entry when absent.
    pub(crate) fn join(
        self: &Arc<Self>,
        ctx: &Ctx,
        station: &str,
        url: &str,
    ) -> Result<Joined, RadioFailure> {
        let mut stations = lock(&self.stations);
        let refuse = |scope: &'static str, limit: usize, failure: RadioFailure| {
            log!(
                ctx,
                warn,
                log_events::OVERLOADED,
                station = station,
                scope = scope,
                limit = limit
            );
            failure
        };
        if self.listeners.load(Ordering::Acquire) >= self.limits.total {
            return Err(refuse(
                "server",
                self.limits.total,
                RadioFailure::TooManyListeners("server"),
            ));
        }
        let (live, start) = if let Some(live) = stations.get(station) {
            (Arc::clone(live), false)
        } else {
            if stations.len() >= self.limits.active_stations {
                return Err(refuse(
                    "stations",
                    self.limits.active_stations,
                    RadioFailure::TooManyStations,
                ));
            }
            let live = Arc::new(Live::new(station, url));
            stations.insert(station.to_owned(), Arc::clone(&live));
            (live, true)
        };
        let Some(id) = live.add_listener(self.limits.per_station) else {
            return Err(refuse(
                "station",
                self.limits.per_station,
                RadioFailure::TooManyListeners("station"),
            ));
        };
        self.listeners.fetch_add(1, Ordering::AcqRel);
        drop(stations);
        Ok(Joined {
            listener: Listener::new(Arc::clone(self), live, id, ctx.clone()),
            start,
        })
    }

    /// The live entry of `station`, if its upstream task is running.
    pub(crate) fn live(&self, station: &str) -> Option<Arc<Live>> {
        lock(&self.stations).get(station).cloned()
    }

    /// Forget `live` if it is still the registered entry of its station.
    pub(crate) fn retire(&self, live: &Arc<Live>) {
        let mut stations = lock(&self.stations);
        if stations
            .get(&live.station)
            .is_some_and(|current| Arc::ptr_eq(current, live))
        {
            stations.remove(&live.station);
        }
    }

    /// Stop the station's upstream and end every listener, for example after
    /// its URL is edited or the station deleted.
    pub(crate) fn evict(&self, station: &str) {
        let removed = lock(&self.stations).remove(station);
        if let Some(live) = removed {
            live.request_stop();
            live.finish(None);
        }
    }

    /// Stop `live` when it still has no listener after the leave numbered
    /// `leaves`; a later join or leave makes this call a no-op.
    pub(crate) fn retire_if_idle(&self, live: &Arc<Live>, leaves: u64) {
        let mut stations = lock(&self.stations);
        if !live.idle_since(leaves) {
            return;
        }
        if stations
            .get(&live.station)
            .is_some_and(|current| Arc::ptr_eq(current, live))
        {
            stations.remove(&live.station);
        }
        drop(stations);
        live.request_stop();
    }

    pub(crate) fn listener_left(&self) {
        self.listeners.fetch_sub(1, Ordering::AcqRel);
    }

    pub(crate) fn linger(&self) -> Duration {
        self.limits.linger
    }

    pub(crate) fn buffer_bytes(&self) -> usize {
        self.limits.buffer_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};
    use timbre_kernel::http::Chunks;
    use timbre_kernel::{Format, LogFilter, Logger, Registry, ThreadRuntime};

    fn ctx() -> Ctx {
        let logger = Logger::new(
            LogFilter::default(),
            Format::Json,
            Box::new(timbre_kernel::testing::Shared::default()),
            timbre_kernel::testing::fixed,
        );
        let kernel = Registry::new().finish(logger, Arc::new(ThreadRuntime::new()));
        Ctx::root(&kernel)
    }

    fn hub(active_stations: usize, per_station: usize, total: usize) -> Arc<Hub> {
        Arc::new(Hub::new(Limits {
            active_stations,
            per_station,
            total,
            buffer_bytes: 100,
            linger: Duration::ZERO,
        }))
    }

    fn poll(listener: &mut Listener) -> Poll<Option<Result<Vec<u8>, &'static str>>> {
        let mut cx = Context::from_waker(Waker::noop());
        Pin::new(listener)
            .poll_chunk(&mut cx)
            .map(|next| next.map(|item| item.map_err(|err| err.code().as_str())))
    }

    #[test]
    fn slow_listener_is_dropped_and_the_others_keep_playing() {
        let ctx = ctx();
        let hub = hub(4, 4, 8);
        let mut fast = hub.join(&ctx, "s", "http://a.example/").unwrap().listener;
        let mut slow = hub.join(&ctx, "s", "http://a.example/").unwrap().listener;
        let live = Arc::clone(fast.live());
        live.set_live("audio/mpeg");

        assert_eq!(live.broadcast(&[1; 60], hub.buffer_bytes()), 0);
        assert_eq!(poll(&mut fast), Poll::Ready(Some(Ok(vec![1; 60]))));
        assert_eq!(live.broadcast(&[2; 60], hub.buffer_bytes()), 1);
        assert_eq!(poll(&mut fast), Poll::Ready(Some(Ok(vec![2; 60]))));
        assert_eq!(poll(&mut fast), Poll::Pending);

        assert_eq!(
            poll(&mut slow),
            Poll::Ready(Some(Err("radio.listener_lagged")))
        );
        assert_eq!(poll(&mut slow), Poll::Ready(None));
        assert_eq!(live.broadcast(&[3; 60], hub.buffer_bytes()), 0);
        assert_eq!(poll(&mut fast), Poll::Ready(Some(Ok(vec![3; 60]))));
    }

    #[test]
    fn limits_refuse_with_their_own_scope_and_free_up_on_leave() {
        let ctx = ctx();
        let hub = hub(2, 2, 3);
        let first = hub.join(&ctx, "one", "http://a.example/").unwrap();
        assert!(first.start);
        let second = hub.join(&ctx, "one", "http://a.example/").unwrap();
        assert!(!second.start);
        assert!(matches!(
            hub.join(&ctx, "one", "http://a.example/").err(),
            Some(RadioFailure::TooManyListeners("station"))
        ));
        let _two = hub.join(&ctx, "two", "http://b.example/").unwrap();
        assert!(matches!(
            hub.join(&ctx, "three", "http://c.example/").err(),
            Some(RadioFailure::TooManyListeners("server"))
        ));
        drop(second);
        assert!(matches!(
            hub.join(&ctx, "three", "http://c.example/").err(),
            Some(RadioFailure::TooManyStations)
        ));
        let again = hub.join(&ctx, "one", "http://a.example/").unwrap();
        assert!(!again.start);
    }
}
