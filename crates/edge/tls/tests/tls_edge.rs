//! End-to-end tests for `timbre-edge-tls`: config validation, server-side PQ
//! preference (`X25519MLKEM768` even against classical-first clients), HTTP/2 +
//! HTTP/1.1 ALPN enforcement, HSTS, slowloris TLS + HTTP/2 preface timeouts,
//! TLS 1.2 / unknown-ALPN refusal, and loopback handshake latency.

#![cfg(feature = "acme")]

mod common;

use common::{CaptureLeafVerifier, LogBuf, TempDir, wait_for_log, wait_listening};
use hyper::client::conn::{http1, http2};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, NamedGroup};
use std::sync::Arc;
use std::time::{Duration, Instant};
use timbre_edge_config::Config;
use timbre_edge_http::HttpConfig;
use timbre_edge_runtime::TokioRuntime;
use timbre_edge_tls::failures::INVALID_CONFIG;
use timbre_edge_tls::{
    DEFAULT_HSTS_VALUE, PqKxPolicy, TlsConfig, TlsMinVersion, TlsMode, TlsProviderChoice,
    graviola_cpu_supported, prepare,
};
use timbre_kernel::http::{Body, Method, Response};
use timbre_kernel::{Ctx, Format, Guard, LogFilter, Logger, Registry};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

#[test]
fn validates_tls_config_modes_pq_constraints_and_defaults() {
    let dir = TempDir::new("cfg");
    let parse = |body: &str| {
        let p = dir.path().join("t.toml");
        std::fs::write(&p, body).expect("write toml");
        let cfg = Config::load_file_only(&p).expect("load toml");
        TlsConfig::from_config(&cfg, "data")
    };

    let disabled = parse("").expect("disabled default");
    assert!(!disabled.enabled);

    let ss = parse("[tls]\nenabled = true\nmode = \"self_signed\"\n").expect("self_signed");
    assert_eq!(ss.mode, TlsMode::SelfSigned);
    assert!(!ss.hsts);

    let acme = parse("[tls]\nenabled = true\nmode = \"acme\"\ndomains = [\"Music.Example.COM\"]\n")
        .expect("acme");
    assert_eq!(acme.domains, vec!["music.example.com"]);
    assert!(acme.hsts);

    // Every invalid combination must fail with `tls.invalid_config`.
    for bad in [
        "[tls]\nenabled = true\nmode = \"self_signed\"\npq_kx = \"require\"\nmin_version = \"1.2\"\n",
        "[tls]\nenabled = true\nmode = \"manual\"\n",
        "[tls]\nenabled = true\nmode = \"acme\"\ndomains = [\"*.example.com\"]\n",
        "[tls]\nenabled = true\nmode = \"acme\"\ndomains = [\"a.example.com\"]\ndirectory = \"http://insecure\"\n",
        "[tls]\nenabled = true\nmode = \"acme\"\ndomains = [\"a.example.com\"]\ndirectory = \"https://user:pass@acme.example/dir\"\n",
    ] {
        let err = parse(bad).expect_err(bad);
        assert_eq!(err.code(), INVALID_CONFIG, "{bad}");
    }
}

#[expect(clippy::expect_used, reason = "test helper")]
fn client_cfg(
    provider: Arc<rustls::crypto::CryptoProvider>,
    versions: &[&'static rustls::SupportedProtocolVersion],
    alpn: &[&[u8]],
) -> Arc<ClientConfig> {
    let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .expect("versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(CaptureLeafVerifier::default()))
        .with_no_client_auth();
    cfg.alpn_protocols = alpn.iter().map(|p| (*p).to_vec()).collect();
    Arc::new(cfg)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies PQ preference, ALPN, HSTS, timeouts, refusals and latency on one server"
)]
fn serves_https_with_pq_kx_http2_http1_hsts_timeouts_and_latency() {
    let dir = TempDir::new("serve");
    TokioRuntime::block_on(async {
        let runtime = TokioRuntime::current();
        let logs = LogBuf::default();
        let mut reg = Registry::new();
        reg.route(Method::Get, "/ping", Guard::Public, |_ctx, _req| {
            Box::pin(async { Ok(Response::new(200).with_body(Body::Bytes(b"pong".to_vec()))) })
        })
        .expect("route");
        let kernel = reg.finish(
            Logger::new(
                LogFilter::parse("info,tls=debug").expect("filter"),
                Format::Json,
                Box::new(logs.clone()),
                timbre_kernel::testing::fixed,
            ),
            Arc::clone(&runtime) as Arc<dyn timbre_kernel::Runtime>,
        );
        let ctx = Ctx::root(&kernel);

        let tls_cfg = TlsConfig {
            enabled: true,
            mode: TlsMode::SelfSigned,
            provider: TlsProviderChoice::Auto,
            pq_kx: PqKxPolicy::Prefer,
            min_version: TlsMinVersion::Tls13,
            hsts: true,
            state_dir: dir.path().join("tls"),
            ..TlsConfig::default()
        };
        let prepared = prepare(&ctx, &tls_cfg).await.expect("prepare tls");
        let expected_provider = if graviola_cpu_supported() {
            "graviola"
        } else {
            "aws-lc-rs"
        };
        assert_eq!(prepared.provider.name, expected_provider);
        let acceptor = Arc::clone(&prepared.acceptor);
        prepared.spawn_background(&ctx);

        let http_cfg = HttpConfig {
            listen: vec!["127.0.0.1:0".to_owned()],
            header_read_timeout: Duration::from_millis(250),
            ..HttpConfig::default()
        };
        let serve_ctx = ctx.clone();
        let serve_task = tokio::spawn(async move {
            timbre_edge_http::serve_with_acceptor(serve_ctx, http_cfg, Some(acceptor)).await
        });
        let addr = wait_listening(&logs).await.expect("listening addr");

        // 1. Classical-first client `[X25519, X25519MLKEM768]` MUST still
        // negotiate `X25519MLKEM768` over HTTP/2 with HSTS.
        let mut classical_first = rustls::crypto::aws_lc_rs::default_provider();
        classical_first.kx_groups = vec![
            rustls::crypto::aws_lc_rs::kx_group::X25519,
            rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768,
        ];
        let h2_cfg = client_cfg(
            Arc::new(classical_first),
            &[&rustls::version::TLS13],
            &[b"h2", b"http/1.1"],
        );
        let tcp = TcpStream::connect(addr).await.expect("tcp");
        let tls = TlsConnector::from(Arc::clone(&h2_cfg))
            .connect(ServerName::try_from("localhost").expect("sni"), tcp)
            .await
            .expect("h2 tls");
        assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
        assert_eq!(
            tls.get_ref()
                .1
                .negotiated_key_exchange_group()
                .map(rustls::crypto::SupportedKxGroup::name),
            Some(NamedGroup::X25519MLKEM768),
            "server must prefer X25519MLKEM768 even when client lists X25519 first"
        );
        let (mut sender, conn) = http2::handshake(
            hyper_util::rt::TokioExecutor::new(),
            hyper_util::rt::TokioIo::new(tls),
        )
        .await
        .expect("h2 handshake");
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let req = hyper::Request::builder()
            .uri("https://localhost/ping")
            .body(http_body_util::Empty::<bytes::Bytes>::new())
            .expect("req");
        let resp = sender.send_request(req).await.expect("h2 resp");
        assert_eq!(resp.status(), 200);
        assert_eq!(
            resp.headers()
                .get("strict-transport-security")
                .and_then(|v| v.to_str().ok()),
            Some(DEFAULT_HSTS_VALUE)
        );

        // 2. Classical-only client succeeds under `prefer` over HTTP/1.1 and logs non-PQ warning.
        let mut classical_only = rustls::crypto::aws_lc_rs::default_provider();
        classical_only.kx_groups = vec![rustls::crypto::aws_lc_rs::kx_group::X25519];
        let h1_cfg = client_cfg(
            Arc::new(classical_only),
            &[&rustls::version::TLS13],
            &[b"http/1.1"],
        );
        let tcp = TcpStream::connect(addr).await.expect("tcp h1");
        let tls = TlsConnector::from(h1_cfg)
            .connect(ServerName::try_from("localhost").expect("sni"), tcp)
            .await
            .expect("h1 tls");
        assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
        let (mut s1, c1) = http1::handshake(hyper_util::rt::TokioIo::new(tls))
            .await
            .expect("h1 handshake");
        tokio::spawn(async move {
            let _ = c1.await;
        });
        let r1 = s1
            .send_request(
                hyper::Request::builder()
                    .uri("/ping")
                    .header("host", "localhost")
                    .body(http_body_util::Empty::<bytes::Bytes>::new())
                    .expect("req"),
            )
            .await
            .expect("h1 resp");
        assert_eq!(r1.status(), 200);

        // 3. Unknown ALPN and TLS 1.2-only clients are both refused.
        let bad_alpn = client_cfg(
            Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
            &[&rustls::version::TLS13],
            &[b"smtp"],
        );
        let tcp = TcpStream::connect(addr).await.expect("tcp bad alpn");
        assert!(
            TlsConnector::from(bad_alpn)
                .connect(ServerName::try_from("localhost").expect("sni"), tcp)
                .await
                .is_err(),
            "unknown ALPN must be rejected"
        );
        let tls12_only = client_cfg(
            Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
            &[&rustls::version::TLS12],
            &[b"http/1.1"],
        );
        let tcp = TcpStream::connect(addr).await.expect("tcp tls12");
        assert!(
            TlsConnector::from(tls12_only)
                .connect(ServerName::try_from("localhost").expect("sni"), tcp)
                .await
                .is_err(),
            "TLS 1.2 client must be rejected when min_version=1.3"
        );

        // 4. Pre-TLS slowloris socket MUST be closed by the server within header_read_timeout.
        let mut silent = TcpStream::connect(addr).await.expect("silent tcp");
        let mut scratch = [0u8; 16];
        let closed = tokio::time::timeout(Duration::from_secs(2), silent.read(&mut scratch))
            .await
            .expect("pre-TLS slowloris must close promptly");
        assert_eq!(
            closed.expect("eof read"),
            0,
            "server must close silent peer"
        );
        assert!(
            wait_for_log(&logs, r#""reason":"timeout""#).await,
            "timeout must be logged: {}",
            logs.text()
        );

        // 5. Post-TLS HTTP/2 preface slowloris MUST also close within header_read_timeout.
        let tcp = TcpStream::connect(addr).await.expect("stalled h2 tcp");
        let mut stalled_h2 = TlsConnector::from(Arc::clone(&h2_cfg))
            .connect(ServerName::try_from("localhost").expect("sni"), tcp)
            .await
            .expect("stalled h2 tls");
        let _ = stalled_h2.write_all(b"P").await;
        let drained = tokio::time::timeout(Duration::from_secs(2), async {
            let mut buf = [0u8; 256];
            loop {
                match stalled_h2.read(&mut buf).await {
                    Ok(0) | Err(_) => return true,
                    Ok(_) => {}
                }
            }
        })
        .await;
        assert!(
            drained.is_ok_and(|closed| closed),
            "post-TLS stalled HTTP/2 preface must close within header_read_timeout"
        );

        // 6. Loopback PQ handshake latency check (ADR 0002: <5 ms release).
        let mut samples = Vec::new();
        for _ in 0..5 {
            let t0 = Instant::now();
            let tcp = TcpStream::connect(addr).await.expect("bench tcp");
            let _tls = TlsConnector::from(Arc::clone(&h2_cfg))
                .connect(ServerName::try_from("localhost").expect("sni"), tcp)
                .await
                .expect("bench tls");
            samples.push(t0.elapsed());
        }
        samples.sort();
        #[cfg(not(debug_assertions))]
        let budget = Duration::from_millis(5);
        #[cfg(debug_assertions)]
        let budget = Duration::from_millis(100);
        assert!(
            samples[2] < budget,
            "median loopback PQ handshake {:?} exceeded {:?}",
            samples[2],
            budget
        );

        runtime.trigger_shutdown();
        serve_task.await.expect("join").expect("serve ok");
        assert!(kernel.flush_log());
        let logged = logs.text();
        assert!(
            logged.contains("\"event\":\"tls.provider_selected\""),
            "{logged}"
        );
        assert!(
            logged.contains("\"event\":\"tls.non_pq_handshake\""),
            "{logged}"
        );
    })
    .expect("tokio");
}
