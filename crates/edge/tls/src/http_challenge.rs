//! Hardened minimal HTTP/1.1 listener for ACME `http-01` domain validation and
//! optional fixed-domain `308` HTTPS redirection.

mod parse;

#[cfg(feature = "fuzzing")]
pub use parse::ParsedChallengeRequest;
#[cfg(all(feature = "acme", not(feature = "fuzzing")))]
use parse::ParsedChallengeRequest;
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) use parse::is_safe_redirect_target;
pub(crate) use parse::{is_valid_acme_token, parse_http_challenge_request};

#[cfg(feature = "acme")]
use crate::acceptor::ChallengeStore;
#[cfg(feature = "acme")]
use crate::failures::TlsFailure;
#[cfg(feature = "acme")]
use crate::log_events;
#[cfg(feature = "acme")]
use std::collections::HashMap;
#[cfg(feature = "acme")]
use std::net::{IpAddr, SocketAddr};
#[cfg(feature = "acme")]
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(feature = "acme")]
use std::time::Duration;
#[cfg(feature = "acme")]
use timbre_kernel::{Ctx, Fallible, log};
#[cfg(feature = "acme")]
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
#[cfg(feature = "acme")]
use tokio::net::{TcpListener, TcpStream};
#[cfg(feature = "acme")]
use tokio::sync::Semaphore;

#[cfg(feature = "acme")]
const MAX_CHALLENGE_CONNS: usize = 64;
#[cfg(feature = "acme")]
const MAX_CONNS_PER_IP: usize = 4;
#[cfg(feature = "acme")]
const MAX_REQUEST_BYTES: usize = 4096;
#[cfg(feature = "acme")]
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(feature = "acme")]
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);

/// Bind the `http-01` challenge listener synchronously at startup so bind
/// failures abort startup cleanly instead of failing inside a background task.
///
/// # Errors
/// Returns `tls.io_failed` when `address` cannot be parsed or bound.
#[cfg(feature = "acme")]
pub(crate) async fn bind_http_challenge(ctx: &Ctx, address: &str) -> Fallible<TcpListener> {
    let parsed: SocketAddr = address.parse().map_err(|err| {
        TlsFailure::IoFailed {
            reason: format!("invalid http_challenge_listen `{address}`: {err}"),
        }
        .boxed()
    })?;
    let listener = TcpListener::bind(parsed).await.map_err(|err| {
        TlsFailure::IoFailed {
            reason: format!("cannot bind http_challenge_listen `{address}`: {err}"),
        }
        .boxed()
    })?;
    let bound = listener.local_addr().map_err(|err| {
        TlsFailure::IoFailed {
            reason: format!("cannot inspect http_challenge_listen `{address}`: {err}"),
        }
        .boxed()
    })?;
    log!(
        ctx,
        info,
        log_events::HTTP_CHALLENGE_LISTENING,
        addr = bound.to_string(),
    );
    Ok(listener)
}

#[cfg(feature = "acme")]
struct IpTicket {
    ip: IpAddr,
    counts: Arc<Mutex<HashMap<IpAddr, usize>>>,
}

#[cfg(feature = "acme")]
impl Drop for IpTicket {
    fn drop(&mut self) {
        let mut map = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = map.get_mut(&self.ip) {
            *held = held.saturating_sub(1);
            if *held == 0 {
                map.remove(&self.ip);
            }
        }
    }
}

#[cfg(feature = "acme")]
fn admit_ip(counts: &Arc<Mutex<HashMap<IpAddr, usize>>>, raw: IpAddr) -> Option<IpTicket> {
    let ip = raw.to_canonical();
    let mut map = counts.lock().unwrap_or_else(PoisonError::into_inner);
    let held = map.get(&ip).copied().unwrap_or(0);
    if held >= MAX_CONNS_PER_IP {
        return None;
    }
    map.insert(ip, held + 1);
    Some(IpTicket {
        ip,
        counts: Arc::clone(counts),
    })
}

/// Drive the `http-01` listener until `ctx.shutdown()`.
#[cfg(feature = "acme")]
pub(crate) async fn serve_http_challenge(
    ctx: Ctx,
    listener: TcpListener,
    challenges: Arc<ChallengeStore>,
    redirect_domain: Option<String>,
) {
    let slots = Arc::new(Semaphore::new(MAX_CHALLENGE_CONNS));
    let per_ip: Arc<Mutex<HashMap<IpAddr, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    loop {
        let permit = tokio::select! {
            () = ctx.shutdown() => return,
            res = Arc::clone(&slots).acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => return,
            }
        };
        let accepted = tokio::select! {
            () = ctx.shutdown() => return,
            res = listener.accept() => res,
        };
        let Ok((stream, peer)) = accepted else {
            tokio::select! {
                () = ctx.shutdown() => return,
                () = tokio::time::sleep(ACCEPT_ERROR_BACKOFF) => continue,
            }
        };
        let Some(ip_ticket) = admit_ip(&per_ip, peer.ip()) else {
            drop(stream);
            drop(permit);
            continue;
        };
        let challenges = Arc::clone(&challenges);
        let redirect_domain = redirect_domain.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ip_ticket = ip_ticket;
            let _ = tokio::time::timeout(
                REQUEST_TIMEOUT,
                handle_connection(stream, &challenges, redirect_domain.as_deref()),
            )
            .await;
        });
    }
}

#[cfg(feature = "acme")]
async fn handle_connection(
    mut stream: TcpStream,
    challenges: &ChallengeStore,
    redirect_domain: Option<&str>,
) {
    let mut buf = vec![0u8; MAX_REQUEST_BYTES];
    let mut used = 0usize;
    loop {
        if used >= MAX_REQUEST_BYTES {
            let _ =
                write_simple(&mut stream, "431 Request Header Fields Too Large", &[], b"").await;
            return;
        }
        let Some(slice) = buf.get_mut(used..) else {
            return;
        };
        let Ok(n) = stream.read(slice).await else {
            return;
        };
        if n == 0 {
            return;
        }
        used += n;
        if let Some(head) = buf.get(..used)
            && head.windows(4).any(|w| w == b"\r\n\r\n")
        {
            break;
        }
    }
    let Some(raw) = buf.get(..used) else {
        return;
    };
    match parse_http_challenge_request(raw) {
        ParsedChallengeRequest::Challenge { head, token } => {
            if let Some(auth) = challenges.get_http01(token) {
                let body = if head { &[][..] } else { auth.as_bytes() };
                let len_str = auth.len().to_string();
                let headers = [
                    ("Content-Type", "text/plain; charset=utf-8"),
                    ("Content-Length", len_str.as_str()),
                    ("Cache-Control", "no-store"),
                    ("X-Content-Type-Options", "nosniff"),
                ];
                let _ = write_response(&mut stream, "200 OK", &headers, body).await;
            } else {
                let _ = write_simple(&mut stream, "404 Not Found", &[], b"").await;
            }
        }
        ParsedChallengeRequest::Redirect(target) => {
            if let Some(domain) = redirect_domain {
                let location = format!("https://{domain}{target}");
                let _ = write_simple(
                    &mut stream,
                    "308 Permanent Redirect",
                    &[("Location", location.as_str())],
                    b"",
                )
                .await;
            } else {
                let _ = write_simple(&mut stream, "404 Not Found", &[], b"").await;
            }
        }
        ParsedChallengeRequest::NotFound => {
            let _ = write_simple(&mut stream, "404 Not Found", &[], b"").await;
        }
        ParsedChallengeRequest::BadRequest => {
            let _ = write_simple(&mut stream, "400 Bad Request", &[], b"").await;
        }
        ParsedChallengeRequest::MethodNotAllowed => {
            let _ = write_simple(
                &mut stream,
                "405 Method Not Allowed",
                &[("Allow", "GET, HEAD")],
                b"",
            )
            .await;
        }
        ParsedChallengeRequest::VersionNotSupported => {
            let _ = write_simple(&mut stream, "505 HTTP Version Not Supported", &[], b"").await;
        }
    }
}

#[cfg(feature = "acme")]
async fn write_simple(
    stream: &mut TcpStream,
    status: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let len_str = body.len().to_string();
    let mut all = Vec::with_capacity(headers.len() + 2);
    all.extend_from_slice(headers);
    all.push(("Content-Length", len_str.as_str()));
    all.push(("X-Content-Type-Options", "nosniff"));
    write_response(stream, status, &all, body).await
}

#[cfg(feature = "acme")]
async fn write_response(
    stream: &mut TcpStream,
    status: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (name, value) in headers {
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    stream.write_all(out.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.shutdown().await
}

#[cfg(all(test, feature = "acme"))]
mod tests {
    use super::*;
    use std::sync::Arc;
    use timbre_edge_runtime::TokioRuntime;
    use timbre_kernel::{Format, LogFilter, Logger, Registry};

    #[test]
    fn serves_acme_token_rejects_bad_tokens_and_ignores_forged_host_on_redirect() {
        TokioRuntime::block_on(async {
            let runtime = TokioRuntime::current();
            let kernel = Registry::new().finish(
                Logger::new(
                    LogFilter::default(),
                    Format::Json,
                    Box::new(Vec::<u8>::new()),
                    timbre_kernel::testing::fixed,
                ),
                Arc::clone(&runtime) as Arc<dyn timbre_kernel::Runtime>,
            );
            let ctx = Ctx::root(&kernel);
            let challenges = Arc::new(ChallengeStore::default());
            let _guard = challenges.insert_http01(
                "tok_ABC-123".to_owned(),
                "tok_ABC-123.thumbprint".to_owned(),
            );
            let listener = bind_http_challenge(&ctx, "127.0.0.1:0")
                .await
                .expect("bind");
            let addr = listener.local_addr().expect("addr");
            let server_ctx = ctx.clone();
            let server_challenges = Arc::clone(&challenges);
            let handle = tokio::spawn(async move {
                serve_http_challenge(
                    server_ctx,
                    listener,
                    server_challenges,
                    Some("music.example.com".to_owned()),
                )
                .await;
            });

            let ok = raw_http(
                addr,
                "GET /.well-known/acme-challenge/tok_ABC-123 HTTP/1.1\r\nHost: any\r\n\r\n",
            )
            .await;
            assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ok}");
            assert!(ok.contains("X-Content-Type-Options: nosniff\r\n"), "{ok}");
            assert!(ok.ends_with("\r\n\r\ntok_ABC-123.thumbprint"), "{ok}");

            let bad = raw_http(
                addr,
                "GET /.well-known/acme-challenge/../secret HTTP/1.1\r\nHost: any\r\n\r\n",
            )
            .await;
            assert!(bad.starts_with("HTTP/1.1 404 Not Found\r\n"), "{bad}");

            let redir = raw_http(
                addr,
                "GET /rest/ping HTTP/1.1\r\nHost: evil.attacker\r\n\r\n",
            )
            .await;
            assert!(
                redir.starts_with("HTTP/1.1 308 Permanent Redirect\r\n"),
                "{redir}"
            );
            assert!(
                redir.contains("Location: https://music.example.com/rest/ping\r\n"),
                "{redir}"
            );
            assert!(!redir.contains("evil.attacker"), "{redir}");

            let open_redir = raw_http(
                addr,
                "GET //evil.attacker/steal HTTP/1.1\r\nHost: music.example.com\r\n\r\n",
            )
            .await;
            assert!(
                open_redir.starts_with("HTTP/1.1 404 Not Found\r\n"),
                "{open_redir}"
            );

            // Bare LF, non-ASCII target, and bogus HTTP/1.999 are strictly rejected.
            assert_eq!(
                parse_http_challenge_request(b"GET /a HTTP/1.1\nHost: x\r\n\r\n"),
                ParsedChallengeRequest::BadRequest
            );
            assert_eq!(
                parse_http_challenge_request(b"GET /a HTTP/1.999\r\nHost: x\r\n\r\n"),
                ParsedChallengeRequest::VersionNotSupported
            );
            assert!(!is_safe_redirect_target("/cafe\u{0085}x"));

            runtime.trigger_shutdown();
            let _ = handle.await;
        })
        .expect("tokio runtime");
    }

    #[expect(clippy::expect_used, reason = "test helper")]
    async fn raw_http(addr: SocketAddr, req: &str) -> String {
        let mut s = TcpStream::connect(addr).await.expect("connect");
        s.write_all(req.as_bytes()).await.expect("write");
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).await.expect("read");
        String::from_utf8(buf).expect("utf-8")
    }
}
