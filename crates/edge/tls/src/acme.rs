//! Automatic RFC 8555 ACME certificate issuance and renewal using
//! `instant-acme` over Timbre's selected post-quantum `CryptoProvider`.

mod client;

use crate::acceptor::{AlpnGuard, CertSlot, ChallengeStore, Http01Guard};
use crate::config::{AcmeChallenge, TlsConfig};
use crate::failures::TlsFailure;
use crate::http_challenge;
use crate::log_events;
use crate::store::{self, CertMeta, LoadedCert};
use crate::x509;
use client::AcmeHttpClient;
use instant_acme::{
    Account, AccountCredentials, AuthorizationStatus, ChallengeType, HttpClient, Identifier,
    NewAccount, NewOrder, Order, OrderStatus, RetryPolicy,
};
use rustls::crypto::CryptoProvider;
use rustls::sign::CertifiedKey;
use rustls_pki_types::PrivateKeyDer;
use rustls_pki_types::pem::PemObject as _;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};
use timbre_edge_crypto::{ZeroizingBytes, sha256};
use timbre_kernel::{Ctx, Fallible, log};

/// Hard cap on an entire ACME issuance attempt so a hung CA cannot hold
/// challenge slots indefinitely.
const ACME_ORDER_DEADLINE: Duration = Duration::from_mins(5);
/// Interval between routine renewal checks when a valid certificate is active.
const RENEW_CHECK_INTERVAL: Duration = Duration::from_hours(6);
/// Lifetime of an ephemeral RFC 8737 `tls-alpn-01` challenge certificate.
const ALPN_CHALLENGE_LIFETIME: Duration = Duration::from_hours(24);
const NOT_BEFORE_SKEW: Duration = Duration::from_mins(5);
/// Initial retry backoff after an ACME error (doubles up to 1 hour).
const INITIAL_RETRY_BACKOFF: Duration = Duration::from_secs(30);
const MAX_RETRY_BACKOFF: Duration = Duration::from_hours(1);

#[derive(Serialize, Deserialize)]
struct PersistedAccount {
    directory_url: String,
    credentials: AccountCredentials,
}

/// Load a cached ACME certificate from `<state_dir>` only if its saved
/// directory/domain metadata matches `config` and its validity covers `now`.
pub(crate) fn load_cached_cert(
    ctx: &Ctx,
    provider: &CryptoProvider,
    config: &TlsConfig,
    warned_permissive: &AtomicBool,
) -> Option<LoadedCert> {
    let cert_path = config.state_dir.join("acme-cert.pem");
    let key_path = config.state_dir.join("acme-key.pem");
    let meta_path = config.state_dir.join("acme-cert.meta");
    let expected = CertMeta::new(Some(&config.directory_url), &config.domains);
    if !cert_path.exists() || !key_path.exists() || !expected.matches_file(&meta_path) {
        return None;
    }
    let loaded =
        store::load_pem_pair(ctx, provider, &cert_path, &key_path, warned_permissive).ok()?;
    let now = SystemTime::now();
    (loaded.validity.not_before <= now && loaded.validity.remaining(now) > Duration::ZERO)
        .then_some(loaded)
}

/// Build an RFC 8737 `tls-alpn-01` challenge certificate embedding the
/// critical `id-pe-acmeIdentifier` extension for `domain`.
///
/// # Errors
/// Returns `tls.acme_failed` or `tls.cert_invalid` if key or certificate
/// generation fails.
pub fn build_tls_alpn_challenge_cert(
    provider: &CryptoProvider,
    domain: &str,
    digest: &[u8],
) -> Fallible<Arc<CertifiedKey>> {
    let key_pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|err| acme_err(&format!("failed to generate challenge key: {err}")))?;
    let mut params = rcgen::CertificateParams::new(vec![domain.to_owned()])
        .map_err(|err| acme_err(&format!("invalid challenge domain `{domain}`: {err}")))?;
    let now = SystemTime::now();
    params.not_before = now.checked_sub(NOT_BEFORE_SKEW).unwrap_or(now).into();
    params.not_after = now
        .checked_add(ALPN_CHALLENGE_LIFETIME)
        .unwrap_or(now)
        .into();
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    params
        .custom_extensions
        .push(rcgen::CustomExtension::new_acme_identifier(digest));
    let cert = params
        .self_signed(&key_pair)
        .map_err(|err| acme_err(&format!("failed to sign tls-alpn-01 challenge cert: {err}")))?;
    // RFC 8737 marks `id-pe-acmeIdentifier` critical, which `rustls-webpki`'s
    // `EndEntityCert` (invoked by `CertifiedKey::from_der` / `keys_match`)
    // intentionally rejects. Build the `CertifiedKey` directly from the fresh
    // in-memory key pair after verifying X.509 DER validity.
    let _validity = x509::parse_validity(cert.der().as_ref())?;
    let key_pem = ZeroizingBytes::new(key_pair.serialize_pem().into_bytes());
    let private_key = PrivateKeyDer::from_pem_slice(key_pem.expose())
        .map_err(|err| acme_err(&format!("failed to parse challenge key: {err}")))?;
    let signing_key = provider
        .key_provider
        .load_private_key(private_key)
        .map_err(|err| acme_err(&format!("failed to load challenge key: {err}")))?;
    Ok(Arc::new(CertifiedKey::new(
        vec![cert.der().clone()],
        signing_key,
    )))
}

/// Background ACME issuance and renewal loop; exits cleanly on `ctx.shutdown()`.
pub(crate) async fn run_acme_loop(
    ctx: Ctx,
    config: TlsConfig,
    https_provider: Arc<CryptoProvider>,
    acme_provider: Arc<CryptoProvider>,
    cert_slot: Arc<CertSlot>,
    challenges: Arc<ChallengeStore>,
    mut current_cert: Option<LoadedCert>,
) {
    let mut backoff = INITIAL_RETRY_BACKOFF;
    let warned = AtomicBool::new(false);
    loop {
        let now = SystemTime::now();
        let needs_issue = current_cert.as_ref().is_none_or(|c| {
            c.validity.not_before > now || c.validity.remaining(now) <= config.renew_before
        });

        if needs_issue {
            let outcome = tokio::select! {
                () = ctx.shutdown() => return,
                res = tokio::time::timeout(
                    ACME_ORDER_DEADLINE,
                    issue_once(&ctx, &config, &https_provider, &acme_provider, &challenges, &warned),
                ) => match res {
                    Ok(inner) => inner,
                    Err(_) => Err(acme_err("ACME issuance exceeded 5-minute deadline")),
                }
            };
            match outcome {
                Ok(loaded) => {
                    backoff = INITIAL_RETRY_BACKOFF;
                    cert_slot.swap(Arc::clone(&loaded.certified_key));
                    current_cert = Some(loaded);
                    let domains_csv = config.domains.join(",");
                    log!(
                        ctx,
                        info,
                        log_events::ACME_CERT_ISSUED,
                        domains = domains_csv.as_str(),
                    );
                }
                Err(err) => {
                    log!(
                        ctx,
                        warn,
                        log_events::ACME_FAILED,
                        code = err.code().as_str(),
                        reason = format!("{err:?}").chars().take(200).collect::<String>(),
                        retry_secs = backoff.as_secs(),
                    );
                    tokio::select! {
                        () = ctx.shutdown() => return,
                        () = tokio::time::sleep(backoff) => {}
                    }
                    backoff = backoff.saturating_mul(2).min(MAX_RETRY_BACKOFF);
                    continue;
                }
            }
        }

        tokio::select! {
            () = ctx.shutdown() => return,
            () = tokio::time::sleep(RENEW_CHECK_INTERVAL) => {}
        }
    }
}

async fn issue_once(
    ctx: &Ctx,
    config: &TlsConfig,
    https_provider: &Arc<CryptoProvider>,
    acme_provider: &Arc<CryptoProvider>,
    challenges: &Arc<ChallengeStore>,
    warned: &AtomicBool,
) -> Fallible<LoadedCert> {
    let domains_csv = config.domains.join(",");
    log!(
        ctx,
        info,
        log_events::ACME_ORDER_STARTED,
        domains = domains_csv.as_str(),
        directory = config.directory_url.as_str(),
    );
    let account = load_or_create_account(ctx, config, Arc::clone(acme_provider), warned).await?;
    let identifiers: Vec<Identifier> = config
        .domains
        .iter()
        .cloned()
        .map(Identifier::Dns)
        .collect();
    let mut order = account
        .new_order(&NewOrder::new(&identifiers))
        .await
        .map_err(|err| acme_err(&format!("ACME new_order failed: {err}")))?;

    let guards = arm_challenges(&mut order, config, acme_provider, challenges).await?;
    let status = order
        .poll_ready(&RetryPolicy::default())
        .await
        .map_err(|err| acme_err(&format!("ACME poll_ready failed: {err}")))?;
    drop(guards);
    if status != OrderStatus::Ready {
        return Err(acme_err(&format!("ACME order status was {status:?}")));
    }

    let key_pem = ZeroizingBytes::new(
        order
            .finalize()
            .await
            .map_err(|err| acme_err(&format!("ACME finalize failed: {err}")))?
            .into_bytes(),
    );
    let cert_pem = order
        .poll_certificate(&RetryPolicy::default())
        .await
        .map_err(|err| acme_err(&format!("ACME poll_certificate failed: {err}")))?;

    let loaded = store::parse_pem_pair(https_provider, cert_pem.as_bytes(), key_pem.expose())?;
    store::write_secret_file(&config.state_dir.join("acme-key.pem"), key_pem.expose())?;
    store::write_public_file(&config.state_dir.join("acme-cert.pem"), cert_pem.as_bytes())?;
    CertMeta::new(Some(&config.directory_url), &config.domains)
        .write(&config.state_dir.join("acme-cert.meta"))?;
    Ok(loaded)
}

async fn arm_challenges(
    order: &mut Order,
    config: &TlsConfig,
    acme_provider: &Arc<CryptoProvider>,
    challenges: &Arc<ChallengeStore>,
) -> Fallible<(Vec<AlpnGuard>, Vec<Http01Guard>)> {
    let mut alpn_guards = Vec::new();
    let mut http_guards = Vec::new();
    let mut authzs = order.authorizations();
    while let Some(res) = authzs.next().await {
        let mut authz = res.map_err(|err| acme_err(&format!("ACME authorization: {err}")))?;
        if authz.status == AuthorizationStatus::Valid {
            continue;
        }
        if authz.status != AuthorizationStatus::Pending {
            return Err(acme_err("ACME authorization entered unexpected state"));
        }
        let want = match config.challenge {
            AcmeChallenge::TlsAlpn01 => ChallengeType::TlsAlpn01,
            AcmeChallenge::Http01 => ChallengeType::Http01,
        };
        let mut challenge = authz
            .challenge(want)
            .ok_or_else(|| acme_err("ACME server did not offer configured challenge type"))?;
        let domain = challenge.identifier().to_string();
        if !config
            .domains
            .iter()
            .any(|d| d.eq_ignore_ascii_case(&domain))
        {
            return Err(acme_err("ACME server returned unconfigured domain"));
        }
        let key_auth = challenge.key_authorization();
        match config.challenge {
            AcmeChallenge::TlsAlpn01 => {
                let cert = build_tls_alpn_challenge_cert(
                    acme_provider,
                    &domain,
                    key_auth.digest().as_ref(),
                )?;
                alpn_guards.push(challenges.insert_alpn(&domain, cert));
            }
            AcmeChallenge::Http01 => {
                if !http_challenge::is_valid_acme_token(&challenge.token) {
                    return Err(acme_err("ACME server returned invalid HTTP-01 token"));
                }
                http_guards.push(
                    challenges.insert_http01(challenge.token.clone(), key_auth.as_str().to_owned()),
                );
            }
        }
        challenge
            .set_ready()
            .await
            .map_err(|err| acme_err(&format!("ACME challenge set_ready failed: {err}")))?;
    }
    Ok((alpn_guards, http_guards))
}

async fn load_or_create_account(
    ctx: &Ctx,
    config: &TlsConfig,
    provider: Arc<CryptoProvider>,
    warned: &AtomicBool,
) -> Fallible<Account> {
    let account_path = account_file(&config.state_dir, &config.directory_url);
    let http: Box<dyn HttpClient> = Box::new(AcmeHttpClient::new(provider, &config.directory_url)?);
    match std::fs::symlink_metadata(&account_path) {
        Ok(_) => {
            // Fail closed when an existing account key file is unreadable, symlinked
            // or corrupt rather than clobbering the persisted ACME account key.
            let raw = store::io::read_key_file(ctx, &account_path, warned)?;
            let saved: PersistedAccount = serde_json::from_slice(raw.expose())
                .map_err(|err| acme_err(&format!("persisted ACME account is corrupt: {err}")))?;
            if saved.directory_url != config.directory_url {
                return Err(acme_err("persisted ACME account directory_url mismatch"));
            }
            return Account::builder_with_http(http)
                .from_credentials(saved.credentials)
                .await
                .map_err(|err| acme_err(&format!("ACME account restore failed: {err}")));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(store::io_err(&account_path, &err)),
    }
    let contact_str = config.contact.as_ref().map(|c| {
        if c.starts_with("mailto:") {
            c.clone()
        } else {
            format!("mailto:{c}")
        }
    });
    let contacts: Vec<&str> = contact_str.iter().map(String::as_str).collect();
    let (account, credentials) = Account::builder_with_http(http)
        .create(
            &NewAccount {
                contact: &contacts,
                terms_of_service_agreed: true,
                only_return_existing: false,
            },
            config.directory_url.clone(),
            None,
        )
        .await
        .map_err(|err| acme_err(&format!("ACME account creation failed: {err}")))?;
    let persisted = PersistedAccount {
        directory_url: config.directory_url.clone(),
        credentials,
    };
    let mut buf = Vec::with_capacity(1024);
    serde_json::to_writer(&mut buf, &persisted)
        .map_err(|err| acme_err(&format!("ACME account serialization failed: {err}")))?;
    let json = ZeroizingBytes::new(buf);
    store::write_secret_file(&account_path, json.expose())?;
    Ok(account)
}

fn account_file(state_dir: &Path, directory_url: &str) -> PathBuf {
    let digest = sha256(directory_url.as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in digest.as_bytes().iter().take(8) {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    state_dir.join(format!("acme-account-{hex}.json"))
}

pub(super) fn acme_err(reason: &str) -> Box<dyn timbre_kernel::Failure> {
    TlsFailure::AcmeFailed {
        reason: reason.to_owned(),
    }
    .boxed()
}
