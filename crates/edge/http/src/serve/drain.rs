use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tokio::sync::{RwLock, watch};

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(1);
/// The per-process part of every request id, taken from std's OS-seeded hash
/// keys: processes that start in the same nanosecond still differ.
static REQUEST_SEED: std::sync::LazyLock<u64> =
    std::sync::LazyLock::new(|| RandomState::new().hash_one("timbre request id"));

/// The next request id for log correlation (not cryptographic).
pub(crate) fn next_request_id() -> u64 {
    let counter = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    *REQUEST_SEED ^ counter.wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// Monotonic burst-then-interval limiter preventing connection-rejection log floods.
pub(super) struct LogThrottle {
    started: Instant,
    burst: u64,
    interval_secs: u64,
    seen: AtomicU64,
    last_secs: AtomicU64,
}

impl LogThrottle {
    pub(super) fn new(burst: u64, interval_secs: u64) -> Self {
        Self {
            started: Instant::now(),
            burst,
            interval_secs,
            seen: AtomicU64::new(0),
            last_secs: AtomicU64::new(0),
        }
    }

    pub(super) fn allow(&self) -> bool {
        let count = self.seen.fetch_add(1, Ordering::Relaxed) + 1;
        let now = self.started.elapsed().as_secs();
        if count <= self.burst {
            self.last_secs.store(now, Ordering::Relaxed);
            return true;
        }
        let prev = self.last_secs.load(Ordering::Relaxed);
        now.saturating_sub(prev) >= self.interval_secs
            && self
                .last_secs
                .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
    }
}

pub(super) struct Requests {
    cancelled: watch::Sender<bool>,
    active: RwLock<()>,
}

impl Requests {
    pub(super) fn new() -> Self {
        Self {
            cancelled: watch::channel(false).0,
            active: RwLock::new(()),
        }
    }

    pub(super) async fn run<T>(&self, request: impl Future<Output = T>) -> io::Result<T> {
        let _active = self.active.read().await;
        let work = request;
        let mut cancelled = self.cancelled.subscribe();
        tokio::select! {
            biased;
            _ = cancelled.wait_for(|stop| *stop) => Err(io::ErrorKind::Interrupted.into()),
            result = work => Ok(result),
        }
    }

    pub(super) async fn finish(&self) {
        // Hyper can run HTTP/2 service futures separately from their connection.
        self.cancelled.send_replace(true);
        drop(self.active.write().await);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::pending;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::oneshot;

    struct OnDrop(Arc<AtomicBool>);

    impl Drop for OnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    #[test]
    fn finish_waits_for_a_detached_request_to_drop_and_refuses_late_requests() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                let requests = Arc::new(Requests::new());
                let done = Arc::new(AtomicBool::new(false));
                let on_drop = OnDrop(Arc::clone(&done));
                let (started, wait) = oneshot::channel();
                let worker = Arc::clone(&requests);
                let active = tokio::spawn(async move {
                    worker
                        .run(async move {
                            let _on_drop = on_drop;
                            started.send(()).unwrap();
                            pending::<()>().await;
                        })
                        .await
                });
                wait.await.unwrap();
                tokio::time::timeout(std::time::Duration::from_secs(5), requests.finish())
                    .await
                    .unwrap();
                assert!(done.load(Ordering::Acquire));
                assert_eq!(
                    active.await.unwrap().unwrap_err().kind(),
                    io::ErrorKind::Interrupted
                );
                let late = requests.run(async { panic!("late request ran") }).await;
                assert_eq!(late.unwrap_err().kind(), io::ErrorKind::Interrupted);
            });
    }

    #[test]
    fn consecutive_request_ids_never_repeat() {
        let mut seen: Vec<u64> = (0..1000).map(|_| next_request_id()).collect();
        seen.sort_unstable();
        let before = seen.len();
        seen.dedup();
        assert_eq!(seen.len(), before, "no two requests share one id");
    }
}
