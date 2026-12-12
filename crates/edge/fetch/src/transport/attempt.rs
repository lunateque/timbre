//! Bounded connect + TLS attempts within one hop deadline.
//!
//! A lost SYN or handshake packet on a lossy path can stall a fresh
//! connection for longer than the whole hop budget, while a new socket to the
//! same host usually completes in well under a second. Each attempt gets a
//! short budget and a stalled one is abandoned for a fresh socket on the next
//! pinned address; the last attempt that fits gets the rest of the deadline.

use super::{SendParams, TransportStream, connect_any_pinned, wrap_tls};
use crate::failures::TIMEOUT;
use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;
use timbre_kernel::Fallible;
use tokio::net::TcpStream;
use tokio::time::Instant;

/// Budget for one TCP connect plus TLS handshake.
pub(super) const HANDSHAKE_ATTEMPT: Duration = Duration::from_secs(4);

/// Open a stream to one of `addrs`, starting each new attempt at the next
/// address.
pub(super) async fn open_pinned(
    addrs: &[SocketAddr],
    params: &SendParams<'_>,
    budget: Duration,
) -> Fallible<TransportStream> {
    let host_label = params.url.host_str();
    open_stream(params, budget, |attempt, until| {
        let order = rotated(addrs, attempt);
        let host_label = host_label.clone();
        async move { connect_any_pinned(&order, &host_label, until).await }
    })
    .await
}

/// Run `connect` and the TLS handshake, retrying on a timeout while the hop
/// deadline allows. Errors other than a timeout end the hop at once.
pub(super) async fn open_stream<F, Fut>(
    params: &SendParams<'_>,
    budget: Duration,
    mut connect: F,
) -> Fallible<TransportStream>
where
    F: FnMut(usize, Instant) -> Fut,
    Fut: Future<Output = Fallible<TcpStream>>,
{
    let mut attempt = 0_usize;
    loop {
        let until = attempt_deadline(params.deadline, budget);
        let result = match connect(attempt, until).await {
            Ok(tcp) => wrap_tls(tcp, params, until).await,
            Err(err) => Err(err),
        };
        match result {
            Err(err) if err.code() == TIMEOUT && Instant::now() < params.deadline => {
                attempt = attempt.saturating_add(1);
            }
            other => return other,
        }
    }
}

pub(super) fn attempt_deadline(deadline: Instant, budget: Duration) -> Instant {
    let now = Instant::now();
    if deadline.saturating_duration_since(now) < budget.saturating_mul(2) {
        return deadline;
    }
    now.checked_add(budget).unwrap_or(deadline)
}

fn rotated(addrs: &[SocketAddr], attempt: usize) -> Vec<SocketAddr> {
    let start = attempt.checked_rem(addrs.len()).unwrap_or(0);
    addrs
        .iter()
        .cycle()
        .skip(start)
        .take(addrs.len())
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::build_tls_connector;
    use crate::url::ParsedUrl;
    use http::Method;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    async fn silent_listener() -> (SocketAddr, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&accepted);
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                held.push(stream);
            }
        });
        (addr, accepted)
    }

    #[tokio::test]
    async fn stalled_tls_handshake_moves_on_to_the_next_address() {
        let (first, first_hits) = silent_listener().await;
        let (second, second_hits) = silent_listener().await;
        let tls = build_tls_connector().expect("tls");
        let url = ParsedUrl::parse("https://stall.example/cover").expect("url");
        let started = Instant::now();
        let params = SendParams {
            tls: &tls,
            url: &url,
            method: Method::GET,
            range: None,
            if_range: None,
            headers: &[],
            deadline: started + Duration::from_secs(2),
        };

        let err = open_pinned(&[first, second], &params, Duration::from_millis(300))
            .await
            .err()
            .expect("both addresses stall");

        assert_eq!(err.code(), TIMEOUT);
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(first_hits.load(Ordering::SeqCst) >= 1);
        assert!(second_hits.load(Ordering::SeqCst) >= 1);
    }
}
