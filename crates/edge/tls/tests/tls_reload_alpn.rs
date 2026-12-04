//! Tests for `pq_kx = "require"`, manual PEM hot-reload (including corrupt
//! fallback preservation), `tls-alpn-01` challenge isolation, bounded self-signed
//! lifetime & host-change rotation, and Unix key file safety.

#![cfg(feature = "acme")]

mod common;

use common::{CaptureLeafVerifier, LogBuf, TempDir, wait_for_log, wait_listening};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, NamedGroup};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};
use timbre_edge_http::HttpConfig;
use timbre_edge_runtime::TokioRuntime;
use timbre_edge_tls::{
    ACME_TLS_ALPN, PqKxPolicy, TlsConfig, TlsMinVersion, TlsMode, TlsProviderChoice,
    build_tls_alpn_challenge_cert, parse_validity, prepare,
};
use timbre_kernel::http::{Body, Method, Response};
use timbre_kernel::{Ctx, Format, Guard, LogFilter, Logger, Registry};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

#[expect(clippy::expect_used, reason = "test helper")]
fn write_ecdsa_pair(cert_path: &Path, key_path: &Path, cn: &str) -> Vec<u8> {
    let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("key");
    let mut params = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).expect("params");
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, cn);
    let cert = params.self_signed(&kp).expect("sign");
    std::fs::write(cert_path, cert.pem()).expect("write cert");
    std::fs::write(key_path, kp.serialize_pem()).expect("write key");
    cert.der().as_ref().to_vec()
}

#[expect(clippy::expect_used, reason = "test helper")]
async fn connect_tls(
    addr: SocketAddr,
    provider: Arc<rustls::crypto::CryptoProvider>,
    sni: &str,
    alpn: &[&[u8]],
) -> Result<
    (
        tokio_rustls::client::TlsStream<TcpStream>,
        Vec<u8>,
        Option<Vec<u8>>,
    ),
    std::io::Error,
> {
    let slot = Arc::new(Mutex::new(None));
    let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("tls13")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(CaptureLeafVerifier(Arc::clone(&slot))))
        .with_no_client_auth();
    cfg.alpn_protocols = alpn.iter().map(|p| (*p).to_vec()).collect();
    let stream = TcpStream::connect(addr).await?;
    let name = ServerName::try_from(sni.to_owned()).expect("sni");
    let tls = TlsConnector::from(Arc::new(cfg))
        .connect(name, stream)
        .await?;
    let negotiated_alpn = tls.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
    let leaf = slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_default();
    Ok((tls, leaf, negotiated_alpn))
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises pq_kx=require, hot-reload, corrupt reload preservation and acme-tls/1 isolation"
)]
fn pq_require_rejects_classical_and_hot_reload_and_acme_alpn_work_live() {
    let dir = TempDir::new("reload");
    let cert_path = dir.path().join("server.pem");
    let key_path = dir.path().join("server.key");
    let first_der = write_ecdsa_pair(&cert_path, &key_path, "first-cert");

    TokioRuntime::block_on(async {
        let runtime = TokioRuntime::current();
        let logs = LogBuf::default();
        let mut reg = Registry::new();
        reg.route(Method::Get, "/ping", Guard::Public, |_ctx, _req| {
            Box::pin(async { Ok(Response::new(200).with_body(Body::Bytes(b"ok".to_vec()))) })
        })
        .expect("route");
        let kernel = reg.finish(
            Logger::new(
                LogFilter::default(),
                Format::Json,
                Box::new(logs.clone()),
                timbre_kernel::testing::fixed,
            ),
            Arc::clone(&runtime) as Arc<dyn timbre_kernel::Runtime>,
        );
        let ctx = Ctx::root(&kernel);

        let tls_cfg = TlsConfig {
            enabled: true,
            mode: TlsMode::Manual,
            provider: TlsProviderChoice::AwsLcRs,
            pq_kx: PqKxPolicy::Require,
            min_version: TlsMinVersion::Tls13,
            cert_file: Some(cert_path.clone()),
            key_file: Some(key_path.clone()),
            reload_interval: Duration::from_millis(80),
            ..TlsConfig::default()
        };
        let prepared = prepare(&ctx, &tls_cfg).await.expect("prepare");
        let acceptor = Arc::clone(&prepared.acceptor);
        let challenges = Arc::clone(&prepared.challenges);
        let pq_provider = Arc::clone(&prepared.provider.provider);
        prepared.spawn_background(&ctx);

        let http_cfg = HttpConfig {
            listen: vec!["127.0.0.1:0".to_owned()],
            ..HttpConfig::default()
        };
        let serve_ctx = ctx.clone();
        let serve_task = tokio::spawn(async move {
            timbre_edge_http::serve_with_acceptor(serve_ctx, http_cfg, Some(acceptor)).await
        });
        let addr = wait_listening(&logs).await.expect("listening");

        // 1. Classical-only client is rejected under `pq_kx = "require"`.
        let mut classical = rustls::crypto::aws_lc_rs::default_provider();
        classical
            .kx_groups
            .retain(|g| g.name() == NamedGroup::X25519);
        assert!(
            connect_tls(addr, Arc::new(classical), "localhost", &[b"http/1.1"])
                .await
                .is_err(),
            "classical client must fail under pq_kx=require"
        );

        // 2. PQ client receives `first_der`.
        let (_tls, got_first, _) =
            connect_tls(addr, Arc::clone(&pq_provider), "localhost", &[b"http/1.1"])
                .await
                .expect("pq handshake");
        assert_eq!(got_first, first_der);

        // 3. Hot-reload swaps to a new cert with zero downtime.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let second_der = write_ecdsa_pair(&cert_path, &key_path, "second-cert-longer-cn");
        assert_ne!(second_der, first_der);
        assert!(
            wait_for_log(&logs, r#""event":"tls.cert_reloaded""#).await,
            "reload event must fire: {}",
            logs.text()
        );
        let (_tls, got_second, _) =
            connect_tls(addr, Arc::clone(&pq_provider), "localhost", &[b"http/1.1"])
                .await
                .expect("post-reload");
        assert_eq!(got_second, second_der);

        // 4. Corrupt cert fails reload cleanly and keeps serving `second_der`.
        std::fs::write(&cert_path, "not a valid pem").expect("corrupt cert");
        assert!(
            wait_for_log(&logs, r#""event":"tls.cert_reload_failed""#).await,
            "corrupt reload failure must log: {}",
            logs.text()
        );
        let (_tls, still_second, _) =
            connect_tls(addr, Arc::clone(&pq_provider), "localhost", &[b"http/1.1"])
                .await
                .expect("still serving valid cert");
        assert_eq!(still_second, second_der);

        // 5. `tls-alpn-01` challenge cert is isolated from HTTP routes and
        // accepts classical ACME crawlers even under `pq_kx = "require"`.
        let digest = [0xAB_u8; 32];
        let challenge_cert =
            build_tls_alpn_challenge_cert(&pq_provider, "acme.example.com", &digest)
                .expect("challenge cert");
        let challenge_der = challenge_cert.cert[0].as_ref().to_vec();
        let guard = challenges.insert_alpn("acme.example.com", challenge_cert);

        // Normal HTTP/1.1 handshake still gets `second_der`, never `challenge_der`.
        let (_tls, http_leaf, _) = connect_tls(
            addr,
            Arc::clone(&pq_provider),
            "acme.example.com",
            &[b"http/1.1"],
        )
        .await
        .expect("normal https during challenge");
        assert_eq!(http_leaf, second_der);

        // Mixed ALPN `[acme-tls/1, http/1.1]` is refused per RFC 8737 section 3.
        assert!(
            connect_tls(
                addr,
                Arc::clone(&pq_provider),
                "acme.example.com",
                &[ACME_TLS_ALPN, b"http/1.1"],
            )
            .await
            .is_err(),
            "mixed ALPN carrying acme-tls/1 must be rejected"
        );

        // Classical-only ACME crawler succeeds with `[acme-tls/1]` and CANNOT reach HTTP.
        let mut classical_va = rustls::crypto::aws_lc_rs::default_provider();
        classical_va
            .kx_groups
            .retain(|g| g.name() == NamedGroup::X25519);
        let (mut acme_stream, got_acme, got_alpn) = connect_tls(
            addr,
            Arc::new(classical_va),
            "acme.example.com",
            &[ACME_TLS_ALPN],
        )
        .await
        .expect("acme-tls/1 handshake");
        assert_eq!(got_alpn.as_deref(), Some(ACME_TLS_ALPN));
        assert_eq!(got_acme, challenge_der);
        let _ = acme_stream
            .write_all(b"GET /ping HTTP/1.1\r\nHost: acme.example.com\r\n\r\n")
            .await;
        let mut reply = Vec::new();
        let _ = acme_stream.read_to_end(&mut reply).await;
        assert!(
            !reply.starts_with(b"HTTP/"),
            "acme-tls/1 connection must never reach HTTP handlers"
        );
        drop(guard);

        assert!(
            connect_tls(
                addr,
                Arc::clone(&pq_provider),
                "acme.example.com",
                &[ACME_TLS_ALPN],
            )
            .await
            .is_err()
        );

        runtime.trigger_shutdown();
        serve_task.await.expect("join").expect("serve ok");
    })
    .expect("tokio");
}

#[test]
fn self_signed_has_bounded_lifetime_rotates_on_host_change_and_rejects_bad_keys() {
    let dir = TempDir::new("store-sec");
    TokioRuntime::block_on(async {
        let runtime = TokioRuntime::current();
        let logs = LogBuf::default();
        let kernel = Registry::new().finish(
            Logger::new(
                LogFilter::parse("error").expect("error filter"),
                Format::Json,
                Box::new(logs.clone()),
                timbre_kernel::testing::fixed,
            ),
            Arc::clone(&runtime) as Arc<dyn timbre_kernel::Runtime>,
        );
        let ctx = Ctx::root(&kernel);

        let ss_cfg = TlsConfig {
            enabled: true,
            mode: TlsMode::SelfSigned,
            state_dir: dir.path().join("ss"),
            ..TlsConfig::default()
        };
        let first = prepare(&ctx, &ss_cfg).await.expect("first self-signed");
        let second = prepare(&ctx, &ss_cfg).await.expect("second self-signed");
        assert_eq!(
            first.cert_slot.current().cert,
            second.cert_slot.current().cert
        );

        // Generated self-signed cert must have bounded lifetime (<= 366 days), not 2121 years.
        let leaf_der = first.cert_slot.current().cert[0].as_ref().to_vec();
        let validity = parse_validity(&leaf_der).expect("parse self-signed validity");
        let span = validity
            .not_after
            .duration_since(validity.not_before)
            .expect("ordered");
        assert!(
            span <= Duration::from_hours(366 * 24) && validity.not_before <= SystemTime::now(),
            "self-signed lifetime out of bounds: {span:?}"
        );

        let mut updated_cfg = ss_cfg.clone();
        updated_cfg.self_signed_hosts = vec!["localhost".to_owned(), "timbre.local".to_owned()];
        let rotated = prepare(&ctx, &updated_cfg)
            .await
            .expect("rotated self-signed");
        assert_ne!(
            first.cert_slot.current().cert,
            rotated.cert_slot.current().cert
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let ss_key = dir.path().join("ss").join("self-signed-key.pem");
            let mode = std::fs::metadata(&ss_key)
                .expect("stat")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "generated private key must be 0o600");
        }
    })
    .expect("tokio");
}

#[test]
fn rejects_mismatched_key_symlink_and_warns_permissive() {
    let dir = TempDir::new("key-sec");
    TokioRuntime::block_on(async {
        let runtime = TokioRuntime::current();
        let logs = LogBuf::default();
        let kernel = Registry::new().finish(
            Logger::new(
                LogFilter::parse("error").expect("error filter"),
                Format::Json,
                Box::new(logs.clone()),
                timbre_kernel::testing::fixed,
            ),
            Arc::clone(&runtime) as Arc<dyn timbre_kernel::Runtime>,
        );
        let ctx = Ctx::root(&kernel);

        let (cert_a, key_a) = (dir.path().join("a.pem"), dir.path().join("a.key"));
        let (cert_b, key_b) = (dir.path().join("b.pem"), dir.path().join("b.key"));
        write_ecdsa_pair(&cert_a, &key_a, "cert-a");
        write_ecdsa_pair(&cert_b, &key_b, "cert-b");
        let mismatch = TlsConfig {
            enabled: true,
            mode: TlsMode::Manual,
            cert_file: Some(cert_a.clone()),
            key_file: Some(key_b),
            ..TlsConfig::default()
        };
        let err = prepare(&ctx, &mismatch).await.err().expect("mismatch");
        assert_eq!(err.code(), timbre_edge_tls::failures::CERT_INVALID);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&key_a, std::fs::Permissions::from_mode(0o644)).expect("ch");
            let perm = TlsConfig {
                enabled: true,
                mode: TlsMode::Manual,
                cert_file: Some(cert_a.clone()),
                key_file: Some(key_a.clone()),
                ..TlsConfig::default()
            };
            let _ok = prepare(&ctx, &perm).await.expect("loads with warning");
            assert!(kernel.flush_log());
            assert!(
                logs.text()
                    .contains("\"event\":\"tls.key_file_permissive\""),
                "{}",
                logs.text()
            );
            let sym_key = dir.path().join("sym.key");
            std::os::unix::fs::symlink(&key_a, &sym_key).expect("symlink");
            let sym = TlsConfig {
                enabled: true,
                mode: TlsMode::Manual,
                cert_file: Some(cert_a),
                key_file: Some(sym_key),
                ..TlsConfig::default()
            };
            let sym_err = prepare(&ctx, &sym).await.err().expect("symlink fails");
            assert_eq!(sym_err.code(), timbre_edge_tls::failures::KEY_INVALID);
        }
    })
    .expect("tokio");
}
