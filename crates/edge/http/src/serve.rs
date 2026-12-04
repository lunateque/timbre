//! The server: accept, limit, drive connections, drain.
//!
//! One request's path lives in [`crate::request`].

mod drain;

pub(crate) use drain::next_request_id;

use crate::config::HttpConfig;
use crate::detect;
use crate::failures::HttpFailure;
use crate::log_events::{CONNECTIONS_FULL, LISTENING};
use crate::proxy::Trusted;
use crate::request::handle;
use crate::transport::{NegotiatedProtocol, TransportAcceptor};
use crate::write_guard::WriteGuard;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use hyper_util::server::graceful::GracefulShutdown;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use timbre_kernel::{Ctx, Failure, Fallible, log};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

/// The largest header block accepted, in bytes. On HTTP/1.1 hyper refuses
/// a head that does not fit its read buffer (431, or the connection just
/// closes); `max_headers` separately bounds the header count, so both are
/// set from this one number. HTTP/2 is told the same `max_header_list_size`.
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// HTTP/2 multiplexes streams on one connection; without this cap one client
/// could run 200 concurrent streams (hyper's default) past the per-connection
/// slot. HTTP/1.1 handles one request per connection at a time anyway.
const MAX_H2_STREAMS: u32 = 16;
/// How long in-flight responses may take to finish after the stop signal.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// HTTP/2 idle: `PING` after 30 s of quiet and close 30 s later, i.e. the 60 s
/// idle timeout on the one protocol with keep-alive machinery in hyper.
const H2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(30);
/// At most this many live connections at once.
const MAX_CONNECTIONS: usize = 1024;
/// TCP keepalive: start probing after 30 s of an idle socket, one probe every
/// 15 s, and drop the connection after four misses. A peer that vanished
/// without a FIN or RST (a laptop asleep on a network that quietly died)
/// otherwise stays a live connection forever: keepalive is what turns a dead
/// peer into a closed socket, and it covers the case the send-stall guard
/// cannot, because an idle connection has no write to stall.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(30);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const KEEPALIVE_RETRIES: u32 = 4;

/// Serve every address in `config` until `ctx` reports shutdown, then stop
/// accepting, drain in-flight responses for up to ten seconds, and return.
///
/// # Errors
///
/// `http.proxy_invalid` for a malformed trusted proxy, `http.bind_failed`
/// when an address cannot be parsed or bound.
pub fn serve(ctx: Ctx, config: HttpConfig) -> timbre_kernel::BoxFuture<Fallible> {
    serve_with_acceptor(ctx, config, None)
}

/// Serve every address in `config`, wrapping accepted sockets through
/// `acceptor` (for example TLS) when provided.
///
/// # Errors
///
/// `http.proxy_invalid` for a malformed trusted proxy, `http.bind_failed`
/// when an address cannot be parsed or bound.
pub fn serve_with_acceptor(
    ctx: Ctx,
    config: HttpConfig,
    acceptor: Option<Arc<dyn TransportAcceptor>>,
) -> timbre_kernel::BoxFuture<Fallible> {
    Box::pin(run(ctx, config, acceptor))
}

async fn run(
    ctx: Ctx,
    config: HttpConfig,
    acceptor: Option<Arc<dyn TransportAcceptor>>,
) -> Fallible {
    let mut trusted = Vec::new();
    for entry in &config.trusted_proxies {
        trusted.push(Trusted::parse(entry)?);
    }
    let hsts = acceptor.as_deref().and_then(TransportAcceptor::hsts_header);
    let limits = Arc::new(Limits {
        ctx: ctx.clone(),
        config,
        trusted,
        hsts,
        acceptor,
        slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        per_client: Arc::new(Mutex::new(HashMap::new())),
        full_log: drain::LogThrottle::new(5, 10),
        requests: drain::Requests::new(),
    });
    let mut listeners = Vec::new();
    for entry in &limits.config.listen {
        listeners.push(bind(&ctx, entry).await?);
    }
    let graceful = Arc::new(GracefulShutdown::new());
    let mut accepting = tokio::task::JoinSet::new();
    for listener in listeners {
        let limits = Arc::clone(&limits);
        let graceful = Arc::clone(&graceful);
        accepting.spawn(async move {
            loop {
                // Slot before accept: with every slot taken the backlog waits
                // inside the kernel instead of burning spawned tasks.
                let slots = Arc::clone(&limits.slots);
                // The accept set is being shut down at the end of `serve` when
                // acquiring fails: leave the task then.
                let Ok(permit) = slots.acquire_owned().await else {
                    return;
                };
                let Ok((stream, peer)) = listener.accept().await else {
                    continue;
                };
                let limits = Arc::clone(&limits);
                // A fresh watcher per connection: `watcher()` subscribes to the
                // one stop signal held by `graceful`.
                let watcher = graceful.watcher();
                tokio::spawn(async move {
                    // Counted by peer address after accept: a flood of
                    // connections from one address must not starve every
                    // other client of the global slot pool. A peer listed in
                    // `trusted_proxies` is exempt: behind a proxy every real
                    // client shares the proxy's one address, so the cap
                    // there would lock the whole deployment out. The address
                    // stays as it arrived until trust has been decided: an
                    // IPv6 entry must still see a mapped peer's v6 form.
                    let client = match limits.admit(peer.ip()) {
                        Admission::Admitted(ticket) => ticket,
                        Admission::Full => {
                            if limits.full_log.allow() {
                                log!(
                                    limits.ctx,
                                    warn,
                                    CONNECTIONS_FULL,
                                    peer = peer.ip().to_string(),
                                    limit = u64::try_from(limits.config.max_connections_per_client)
                                        .unwrap_or(u64::MAX)
                                );
                            }
                            // The socket drops here: the connection is closed
                            // at once, its global slot with it.
                            return;
                        }
                    };
                    {
                        let _permit = permit;
                        drive(stream, peer, Arc::clone(&limits), watcher).await;
                    }
                    // The peer's own count is released once its drive returns
                    // and the global slot above is back.
                    drop(client);
                });
            }
        });
    }
    ctx.shutdown().await;
    // Stop accepting; in-flight connections keep their permits and are waited
    // for by the drain below.
    accepting.shutdown().await;
    if let Ok(shutdown) = Arc::try_unwrap(graceful) {
        let _ = tokio::time::timeout(DRAIN_TIMEOUT, shutdown.shutdown()).await;
    }
    limits.requests.finish().await;
    Ok(())
}

/// Bind one configured address and log the port actually bound (`:0` gets an
/// ephemeral port the operator must see to connect).
async fn bind(ctx: &Ctx, entry: &str) -> Fallible<TcpListener> {
    let bind_failure = |reason: String| {
        Box::new(HttpFailure::BindFailed {
            address: entry.to_owned(),
            reason,
        }) as Box<dyn Failure>
    };
    let address: SocketAddr = entry
        .parse()
        .map_err(|error: std::net::AddrParseError| bind_failure(error.to_string()))?;
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| bind_failure(error.to_string()))?;
    let bound = listener
        .local_addr()
        .map_err(|error| bind_failure(error.to_string()))?;
    log!(ctx, info, LISTENING, addr = bound.to_string());
    Ok(listener)
}

/// Everything a connection needs that does not change between requests.
pub(crate) struct Limits {
    pub(crate) ctx: Ctx,
    pub(crate) config: HttpConfig,
    pub(crate) trusted: Vec<Trusted>,
    pub(crate) hsts: Option<&'static str>,
    acceptor: Option<Arc<dyn TransportAcceptor>>,
    slots: Arc<Semaphore>,
    /// Live connections per peer address, behind the per-client cap. Only
    /// untrusted peers are counted, so one entry per real client, never one
    /// per proxied browser.
    per_client: Arc<Mutex<HashMap<IpAddr, usize>>>,
    full_log: drain::LogThrottle,
    requests: drain::Requests,
}

/// One admitted peer connection; dropping it frees the peer's slot.
struct PeerTicket {
    peer: IpAddr,
    counts: Arc<Mutex<HashMap<IpAddr, usize>>>,
}

impl Drop for PeerTicket {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = counts.get_mut(&self.peer) {
            // Every decrement belongs to a ticket this map handed out, so the
            // count cannot underflow; the entry leaves once the peer holds
            // nothing, keeping the map bounded by the live peers.
            *held = held.saturating_sub(1);
            if *held == 0 {
                counts.remove(&self.peer);
            }
        }
    }
}

/// Whether one accepted connection may be served under the per-client cap.
enum Admission {
    /// Serve it; the ticket, when there is one, releases the peer's slot.
    Admitted(Option<PeerTicket>),
    /// The peer is already at `max_connections_per_client`.
    Full,
}

impl Limits {
    /// Take one per-client slot for `peer`. A peer inside `trusted_proxies`
    /// is exempt and never counted: behind it every real client shares the
    /// proxy's one address. Trust is decided on the address as accepted;
    /// the count is kept under its canonical form, so a mapped and a plain
    /// IPv4 peer share one quota.
    fn admit(&self, peer: IpAddr) -> Admission {
        if self.trusted.iter().any(|proxy| proxy.contains(peer)) {
            return Admission::Admitted(None);
        }
        let peer = peer.to_canonical();
        let mut counts = self
            .per_client
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let held = counts.get(&peer).copied().unwrap_or_default();
        if held >= self.config.max_connections_per_client {
            return Admission::Full;
        }
        counts.insert(peer, held + 1);
        Admission::Admitted(Some(PeerTicket {
            peer,
            counts: Arc::clone(&self.per_client),
        }))
    }
}

pub(crate) type HyperReply = http::Response<crate::body::Reply>;

/// Drive one connection until it ends or the process stops.
async fn drive(
    mut stream: tokio::net::TcpStream,
    peer: SocketAddr,
    limits: Arc<Limits>,
    graceful: hyper_util::server::graceful::Watcher,
) {
    if stream.set_nodelay(true).is_err() {
        // Nagle stays on; a socket that refuses the option still serves.
    }
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(KEEPALIVE_IDLE)
        .with_interval(KEEPALIVE_INTERVAL)
        .with_retries(KEEPALIVE_RETRIES);
    if socket2::SockRef::from(&stream)
        .set_tcp_keepalive(&keepalive)
        .is_err()
    {
        // Keepalive stays off; a socket that refuses the option still serves.
        // The send-stall guard below bounds the one case that matters most
        // (a dead peer of an in-flight response); a fully idle half-open
        // connection then waits for the next write to find it gone.
    }
    if let Some(acceptor) = limits.acceptor.clone() {
        let Some(accepted) = acceptor
            .accept(stream, peer, limits.config.header_read_timeout)
            .await
        else {
            return;
        };
        if accepted.protocol == Some(NegotiatedProtocol::Http2) {
            let guarded = crate::transport::PrefaceTimeoutIo::new(
                accepted.io,
                limits.config.header_read_timeout,
            );
            serve_io(guarded, accepted.protocol, peer, limits, graceful).await;
        } else {
            serve_io(accepted.io, accepted.protocol, peer, limits, graceful).await;
        }
    } else {
        // hyper's own protocol probe has no timer of its own, so the first bytes
        // are waited for under the header-read budget here: a client that
        // connects and says nothing then releases its slot instead of holding it
        // until the process stops. The bytes stay in the socket (the wait peeks),
        // so hyper makes the same decision from them without waiting again.
        if detect::detect(&mut stream, limits.config.header_read_timeout)
            .await
            .is_none()
        {
            return;
        }
        serve_io(stream, None, peer, limits, graceful).await;
    }
}

async fn serve_io<S>(
    stream: S,
    protocol: Option<NegotiatedProtocol>,
    peer: SocketAddr,
    limits: Arc<Limits>,
    graceful: hyper_util::server::graceful::Watcher,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let io = WriteGuard::new(
        TokioIo::new(stream),
        limits.config.send_stall_timeout,
        limits.ctx.clone(),
        peer.ip().to_string(),
    );
    let ctx = limits.ctx.clone();
    // The builder reads this after the service closure has taken `limits`.
    let header_read_timeout = limits.config.header_read_timeout;
    let service = service_fn(move |request| {
        let ctx = Ctx::clone(&ctx);
        let limits = Arc::clone(&limits);
        async move {
            limits
                .requests
                .run(handle(ctx, Arc::clone(&limits), peer, request))
                .await
        }
    });
    let mut builder = match protocol {
        Some(NegotiatedProtocol::Http1) => AutoBuilder::new(TokioExecutor::new()).http1_only(),
        Some(NegotiatedProtocol::Http2) => AutoBuilder::new(TokioExecutor::new()).http2_only(),
        None => AutoBuilder::new(TokioExecutor::new()),
    };
    builder
        .http1()
        .max_headers(MAX_HEADER_BYTES / 64)
        // The hyper minimum is 8192, comfortably below MAX_HEADER_BYTES.
        .max_buf_size(MAX_HEADER_BYTES)
        .header_read_timeout(header_read_timeout)
        .timer(TokioTimer::new());
    builder
        .http2()
        .max_concurrent_streams(MAX_H2_STREAMS)
        .max_header_list_size(u32::try_from(MAX_HEADER_BYTES).unwrap_or(u32::MAX))
        .keep_alive_interval(H2_KEEP_ALIVE_INTERVAL)
        .keep_alive_timeout(H2_KEEP_ALIVE_INTERVAL)
        .timer(TokioTimer::new());
    let connection = builder.serve_connection_with_upgrades(io, service);
    // A connection error (a client that hung up) is normal; the request log
    // recorded whatever completed.
    let _ = graceful.watch(connection).await;
}
