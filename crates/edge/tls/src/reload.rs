//! Background hot-reload poller for operator-managed PEM certificate files.

use crate::acceptor::CertSlot;
use crate::log_events;
use crate::store;
use rustls::crypto::CryptoProvider;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};
use timbre_kernel::{Ctx, log};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
}

pub(crate) type PairStamps = (Option<FileStamp>, Option<FileStamp>);

/// Poll `cert_path` and `key_path` every `interval` until `ctx.shutdown()`,
/// atomically swapping `cert_slot` whenever a valid new chain or key appears.
#[expect(
    clippy::too_many_arguments,
    reason = "background watcher receives initial stamps and chain snapshot from prepare_manual"
)]
pub(crate) async fn watch_manual_cert(
    ctx: Ctx,
    provider: Arc<CryptoProvider>,
    cert_slot: Arc<CertSlot>,
    cert_path: PathBuf,
    key_path: PathBuf,
    interval: Duration,
    mut last_chain_der: Vec<Vec<u8>>,
    mut last_stamps: PairStamps,
) {
    if interval.is_zero() {
        return;
    }
    let warned = Arc::new(AtomicBool::new(false));
    loop {
        tokio::select! {
            () = ctx.shutdown() => return,
            () = tokio::time::sleep(interval) => {}
        }
        let cp = cert_path.clone();
        let kp = key_path.clone();
        let Ok(next_stamps) = tokio::task::spawn_blocking(move || pair_stamps(&cp, &kp)).await
        else {
            continue;
        };
        if next_stamps == last_stamps {
            continue;
        }
        let load_ctx = ctx.clone();
        let load_prov = Arc::clone(&provider);
        let load_cert = cert_path.clone();
        let load_key = key_path.clone();
        let load_warned = Arc::clone(&warned);
        let Ok(loaded_res) = tokio::task::spawn_blocking(move || {
            store::load_pem_pair(&load_ctx, &load_prov, &load_cert, &load_key, &load_warned)
        })
        .await
        else {
            continue;
        };
        match loaded_res {
            Ok(loaded) => {
                last_stamps = next_stamps;
                if loaded.chain_der != last_chain_der {
                    last_chain_der = loaded.chain_der;
                    cert_slot.swap(loaded.certified_key);
                    log!(
                        ctx,
                        info,
                        log_events::CERT_RELOADED,
                        cert = cert_path.display().to_string(),
                    );
                }
            }
            Err(err) => {
                log!(
                    ctx,
                    warn,
                    log_events::CERT_RELOAD_FAILED,
                    code = err.code().as_str(),
                    cert = cert_path.display().to_string(),
                );
            }
        }
    }
}

pub(crate) fn pair_stamps(cert: &Path, key: &Path) -> PairStamps {
    (file_stamp(cert), file_stamp(key))
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Some(FileStamp {
            modified: meta.modified().ok(),
            len: meta.len(),
            dev: meta.dev(),
            ino: meta.ino(),
            ctime: meta.ctime(),
        })
    }
    #[cfg(not(unix))]
    {
        Some(FileStamp {
            modified: meta.modified().ok(),
            len: meta.len(),
        })
    }
}
