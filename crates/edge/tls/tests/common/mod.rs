//! Shared test harness utilities for `timbre-edge-tls` integration tests.

use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

#[derive(Clone, Default)]
pub(crate) struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogBuf {
    pub(crate) fn text(&self) -> String {
        let guard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&guard).into_owned()
    }
}

pub(crate) struct TempDir(PathBuf);

impl TempDir {
    #[expect(clippy::expect_used, reason = "test scratch directory")]
    pub(crate) fn new(tag: &str) -> Self {
        let rand = u64::from_le_bytes(timbre_edge_crypto::random_bytes::<8>().expect("rng"));
        let path = std::env::temp_dir().join(format!("timbre-tls-{tag}-{rand:016x}"));
        std::fs::create_dir_all(&path).expect("mkdir");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Test-only TLS certificate verifier accepting self-signed certs while
/// optionally capturing the presented leaf DER bytes.
#[derive(Debug, Default)]
pub(crate) struct CaptureLeafVerifier(pub(crate) Arc<Mutex<Option<Vec<u8>>>>);

impl rustls::client::danger::ServerCertVerifier for CaptureLeafVerifier {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        _ints: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(end.as_ref().to_vec());
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _msg: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _msg: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![
            rustls::SignatureScheme::ECDSA_NISTP256_SHA256,
            rustls::SignatureScheme::RSA_PSS_SHA256,
            rustls::SignatureScheme::RSA_PKCS1_SHA256,
            rustls::SignatureScheme::ED25519,
        ]
    }
}

#[expect(clippy::expect_used, reason = "test helper")]
pub(crate) async fn wait_listening(logs: &LogBuf) -> Option<SocketAddr> {
    for _ in 0..200 {
        for line in logs.text().lines() {
            if line.contains("\"event\":\"http.listening\"")
                && let Some(pos) = line.find("\"addr\":\"")
                && let Some(end) = line[pos + 8..].find('"')
            {
                return Some(line[pos + 8..pos + 8 + end].parse().expect("addr"));
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    None
}

pub(crate) async fn wait_for_log(logs: &LogBuf, needle: &str) -> bool {
    for _ in 0..200 {
        if logs.text().contains(needle) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}
