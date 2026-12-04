//! Hot-reloadable TLS acceptor implementing `timbre_edge_http::TransportAcceptor`,
//! with true server-side PQ preference, strict ALPN selection, `acme-tls/1`
//! challenge isolation, and TTL-bounded session caching.

mod state;

pub use state::{AlpnGuard, CertSlot, ChallengeStore, Http01Guard};

use crate::config::{PqKxPolicy, TlsMinVersion};
use crate::failures::TlsFailure;
use crate::log_events;
use crate::provider::{is_pq_group, restrict_to_pq};
use rustls::crypto::CryptoProvider;
use rustls::server::{Acceptor, NoServerSessionStorage};
use rustls::sign::CertifiedKey;
use rustls::{ServerConfig, SupportedProtocolVersion};
use state::{LogRateLimiter, TtlSessionStorage};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use timbre_edge_http::{Accepted, NegotiatedProtocol, TransportAcceptor};
use timbre_kernel::{Ctx, Fallible, Level, log};
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;
use tokio_rustls::LazyConfigAcceptor;

/// RFC 8737 ALPN protocol identifier for ACME `tls-alpn-01`.
pub const ACME_TLS_ALPN: &[u8] = b"acme-tls/1";
const LOG_BURST: u64 = 5;
const LOG_INTERVAL_SECS: u64 = 10;

/// TLS acceptor plugged into `timbre_edge_http::serve_with_acceptor`.
pub struct TlsAcceptor {
    ctx: Ctx,
    main_config: Arc<ServerConfig>,
    pq_only_config: Option<Arc<ServerConfig>>,
    acme_provider: Arc<CryptoProvider>,
    pq_kx: PqKxPolicy,
    challenges: Arc<ChallengeStore>,
    hsts: Option<&'static str>,
    non_pq_limiter: Arc<LogRateLimiter>,
    err_limiter: Arc<LogRateLimiter>,
}

impl TlsAcceptor {
    /// Build a hardened `TlsAcceptor` from the selected crypto provider, live
    /// certificate slot, challenge store and protocol policy.
    ///
    /// # Errors
    /// Returns `tls.invalid_config` if `rustls` rejects the protocol/provider
    /// combination.
    #[expect(
        clippy::too_many_arguments,
        reason = "builder accepts explicit policy knobs without an extra wrapper struct"
    )]
    pub fn new(
        ctx: Ctx,
        provider: &Arc<CryptoProvider>,
        acme_provider: Arc<CryptoProvider>,
        cert_slot: Arc<CertSlot>,
        challenges: Arc<ChallengeStore>,
        pq_kx: PqKxPolicy,
        min_version: TlsMinVersion,
        hsts: Option<&'static str>,
    ) -> Fallible<Self> {
        let versions: &[&'static SupportedProtocolVersion] = match min_version {
            TlsMinVersion::Tls13 => &[&rustls::version::TLS13],
            TlsMinVersion::Tls12 => &[&rustls::version::TLS13, &rustls::version::TLS12],
        };
        let sessions = Arc::new(TtlSessionStorage::default());
        cert_slot.attach_sessions(Arc::clone(&sessions));

        let main_config = build_https_config(
            Arc::clone(provider),
            versions,
            Arc::clone(&cert_slot),
            Arc::clone(&sessions),
        )?;

        // `rustls` selects `kx_groups` in client order even when
        // `ignore_client_order = true`. Under `pq_kx = "prefer"`, keep a
        // PQ-only TLS 1.3 config so any client advertising a hybrid PQ group
        // anywhere in its list negotiates `X25519MLKEM768` rather than a
        // classical group it listed earlier.
        let pq_only_config = if pq_kx == PqKxPolicy::Prefer
            && let Some(pq_provider) = restrict_to_pq(provider)
        {
            Some(build_https_config(
                pq_provider,
                &[&rustls::version::TLS13],
                cert_slot,
                sessions,
            )?)
        } else {
            None
        };

        Ok(Self {
            ctx,
            main_config,
            pq_only_config,
            acme_provider,
            pq_kx,
            challenges,
            hsts,
            non_pq_limiter: Arc::new(LogRateLimiter::new(LOG_BURST, LOG_INTERVAL_SECS)),
            err_limiter: Arc::new(LogRateLimiter::new(LOG_BURST, LOG_INTERVAL_SECS)),
        })
    }
}

fn build_https_config(
    provider: Arc<CryptoProvider>,
    versions: &[&'static SupportedProtocolVersion],
    cert_slot: Arc<CertSlot>,
    sessions: Arc<TtlSessionStorage>,
) -> Fallible<Arc<ServerConfig>> {
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .map_err(|err| {
            TlsFailure::InvalidConfig {
                reason: format!("TLS protocol versions invalid: {err}"),
            }
            .boxed()
        })?
        .with_no_client_auth()
        .with_cert_resolver(cert_slot);
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    cfg.ignore_client_order = true;
    // Disable TLS 1.3 0-RTT early data to prevent replay attacks on API writes.
    cfg.max_early_data_size = 0;
    // Require RFC 7627 Extended Master Secret whenever TLS 1.2 is enabled.
    cfg.require_ems = true;
    cfg.session_storage = sessions;
    Ok(Arc::new(cfg))
}

struct AcceptState {
    ctx: Ctx,
    main_config: Arc<ServerConfig>,
    pq_only_config: Option<Arc<ServerConfig>>,
    acme_provider: Arc<CryptoProvider>,
    pq_kx: PqKxPolicy,
    challenges: Arc<ChallengeStore>,
    non_pq_limiter: Arc<LogRateLimiter>,
    err_limiter: Arc<LogRateLimiter>,
}

impl TransportAcceptor for TlsAcceptor {
    fn accept(
        &self,
        stream: TcpStream,
        peer: SocketAddr,
        budget: Duration,
    ) -> Pin<Box<dyn Future<Output = Option<Accepted>> + Send>> {
        let state = AcceptState {
            ctx: self.ctx.clone(),
            main_config: Arc::clone(&self.main_config),
            pq_only_config: self.pq_only_config.clone(),
            acme_provider: Arc::clone(&self.acme_provider),
            pq_kx: self.pq_kx,
            challenges: Arc::clone(&self.challenges),
            non_pq_limiter: Arc::clone(&self.non_pq_limiter),
            err_limiter: Arc::clone(&self.err_limiter),
        };
        Box::pin(async move {
            match tokio::time::timeout(budget, accept_inner(stream, peer, &state)).await {
                Ok(accepted) => accepted,
                Err(_elapsed) => {
                    log_handshake_err(&state.ctx, &state.err_limiter, peer, || {
                        "timeout".to_owned()
                    });
                    None
                }
            }
        })
    }

    fn hsts_header(&self) -> Option<&'static str> {
        self.hsts
    }
}

async fn accept_inner(
    stream: TcpStream,
    peer: SocketAddr,
    state: &AcceptState,
) -> Option<Accepted> {
    let start = match LazyConfigAcceptor::new(Acceptor::default(), stream).await {
        Ok(start) => start,
        Err(err) => {
            log_handshake_err(&state.ctx, &state.err_limiter, peer, || err.to_string());
            return None;
        }
    };

    let (has_acme_alpn, only_acme_alpn) = match start.client_hello().alpn() {
        Some(protocols) => {
            let mut count: usize = 0;
            let mut saw_acme = false;
            for proto in protocols {
                count = count.saturating_add(1);
                if proto == ACME_TLS_ALPN {
                    saw_acme = true;
                }
            }
            (saw_acme, saw_acme && count == 1)
        }
        None => (false, false),
    };

    // Any ClientHello mentioning `acme-tls/1` is isolated from HTTP routes;
    // per RFC 8737 section 3, only a single-protocol `[acme-tls/1]` list is answered.
    if has_acme_alpn {
        if !only_acme_alpn {
            return None;
        }
        let sni = start.client_hello().server_name().map(str::to_owned)?;
        let challenge_cert = state.challenges.get_alpn(&sni)?;
        let Ok(challenge_cfg) =
            build_acme_challenge_config(Arc::clone(&state.acme_provider), challenge_cert)
        else {
            return None;
        };
        if let Ok(mut tls) = start.into_stream(challenge_cfg).await {
            let _ = tls.shutdown().await;
        }
        return None;
    }

    let chosen_cfg = if let Some(pq_cfg) = &state.pq_only_config
        && should_prefer_pq(
            pq_cfg,
            start.client_hello().named_groups(),
            start.client_hello().cipher_suites(),
        ) {
        Arc::clone(pq_cfg)
    } else {
        Arc::clone(&state.main_config)
    };

    let tls = match start.into_stream(chosen_cfg).await {
        Ok(tls) => tls,
        Err(err) => {
            log_handshake_err(&state.ctx, &state.err_limiter, peer, || err.to_string());
            return None;
        }
    };

    let (_, server_conn) = tls.get_ref();
    let negotiated = server_conn.negotiated_key_exchange_group();
    let negotiated_pq = negotiated.is_some_and(|g| is_pq_group(g.name()));
    if !negotiated_pq {
        if state.pq_kx == PqKxPolicy::Require {
            return None;
        }
        if let Some(total) = state.non_pq_limiter.record() {
            let label = negotiated.map_or_else(
                || "none_resumed_tls12".to_owned(),
                |g| format!("{:?}", g.name()),
            );
            log!(
                state.ctx,
                warn,
                log_events::NON_PQ_HANDSHAKE,
                peer = peer.ip().to_string(),
                group = label.as_str(),
                total = total,
            );
        }
    }

    let protocol = match server_conn.alpn_protocol() {
        Some(b"h2") => NegotiatedProtocol::Http2,
        Some(b"http/1.1") | None => NegotiatedProtocol::Http1,
        Some(_) => return None,
    };

    Some(Accepted {
        io: Box::pin(tls),
        protocol: Some(protocol),
    })
}

/// Switch to the TLS 1.3 PQ-only config only when the client advertises both
/// a server-supported PQ group and a mutually supported TLS 1.3 cipher suite.
fn should_prefer_pq(
    pq_cfg: &ServerConfig,
    client_groups: Option<&[rustls::NamedGroup]>,
    client_suites: &[rustls::CipherSuite],
) -> bool {
    let provider = pq_cfg.crypto_provider();
    let has_pq = client_groups.is_some_and(|offered| {
        offered
            .iter()
            .any(|g| provider.kx_groups.iter().any(|srv| srv.name() == *g))
    });
    has_pq
        && client_suites
            .iter()
            .any(|c| provider.cipher_suites.iter().any(|srv| srv.suite() == *c))
}

fn build_acme_challenge_config(
    provider: Arc<CryptoProvider>,
    cert: Arc<CertifiedKey>,
) -> Result<Arc<ServerConfig>, rustls::Error> {
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(CertSlot::new(cert)));
    cfg.alpn_protocols = vec![ACME_TLS_ALPN.to_vec()];
    cfg.max_early_data_size = 0;
    cfg.send_tls13_tickets = 0;
    cfg.session_storage = Arc::new(NoServerSessionStorage {});
    Ok(Arc::new(cfg))
}

fn log_handshake_err(
    ctx: &Ctx,
    limiter: &LogRateLimiter,
    peer: SocketAddr,
    reason: impl FnOnce() -> String,
) {
    if !ctx.log_enabled(Level::Debug, &log_events::HANDSHAKE_FAILED) {
        return;
    }
    if limiter.record().is_none() {
        return;
    }
    let text = reason();
    let clipped: String = text.chars().take(120).collect();
    log!(
        ctx,
        debug,
        log_events::HANDSHAKE_FAILED,
        peer = peer.ip().to_string(),
        reason = clipped.as_str(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TlsProviderChoice;
    use crate::provider::build_provider_for;
    use rustls::{CipherSuite, NamedGroup};

    #[test]
    fn pq_preference_checks_exact_shared_group_and_tls13_cipher_suite() {
        let base = build_provider_for(
            TlsProviderChoice::Auto,
            PqKxPolicy::Prefer,
            TlsMinVersion::Tls13,
            true,
            crate::provider::graviola_cpu_supported(),
        )
        .expect("provider");
        let pq_provider = restrict_to_pq(&base.provider).expect("pq provider");
        let pq_cfg = ServerConfig::builder_with_provider(pq_provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("tls13")
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(NoopResolver));

        // Classical-first client offering X25519MLKEM768 + TLS 1.3 suite -> prefer PQ.
        assert!(should_prefer_pq(
            &pq_cfg,
            Some(&[NamedGroup::X25519, NamedGroup::X25519MLKEM768]),
            &[CipherSuite::TLS13_AES_256_GCM_SHA384],
        ));
        // Client offering unsupported secp256r1MLKEM768 + classical -> fall back to main_config.
        assert!(!should_prefer_pq(
            &pq_cfg,
            Some(&[NamedGroup::secp256r1MLKEM768, NamedGroup::X25519]),
            &[CipherSuite::TLS13_AES_256_GCM_SHA384],
        ));
        // TLS 1.2-only client advertising X25519MLKEM768 -> fall back to main_config.
        assert!(!should_prefer_pq(
            &pq_cfg,
            Some(&[NamedGroup::X25519MLKEM768, NamedGroup::X25519]),
            &[CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384],
        ));
    }

    #[derive(Debug)]
    struct NoopResolver;

    impl rustls::server::ResolvesServerCert for NoopResolver {
        fn resolve(&self, _: rustls::server::ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
            None
        }
    }
}
