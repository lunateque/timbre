//! Process supervisor pool managing configured out-of-process provider plugins.

use crate::config::PluginEntry;
use crate::failures::ProvidersFailure;
use crate::log_events;
use crate::service::ProvidersCore;
use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};
use timbre_edge_fetch::{host_allowed, is_valid_host_pattern};
use timbre_edge_plugin::{
    CredentialsUpdate, PluginClient, PluginConfig, PluginHello, PluginSupervisor,
};
use timbre_kernel::entity::ProviderId;
use timbre_kernel::providers::{ProviderAuthKind, ProviderDescriptor, ProviderHealth};
use timbre_kernel::{BoxFuture, Ctx, Fallible, Secret, log};

struct ProviderSlot {
    entry: PluginEntry,
    client: Option<PluginClient>,
    fallback_health: ProviderHealth,
}

impl ProviderSlot {
    fn requires_account(&self) -> bool {
        if let Some(admin) = self.entry.requires_account {
            return admin;
        }
        self.client
            .as_ref()
            .and_then(PluginClient::descriptor)
            .is_none_or(|desc| !desc.account_optional)
    }

    fn health(&self) -> ProviderHealth {
        self.client
            .as_ref()
            .map_or(self.fallback_health, PluginClient::health)
    }

    fn descriptor(&self) -> ProviderDescriptor {
        if let Some(mut desc) = self.client.as_ref().and_then(PluginClient::descriptor) {
            desc.account_optional = !self.requires_account();
            return desc;
        }
        ProviderDescriptor {
            id: self.entry.id.clone(),
            display_name: self.entry.id.as_str().to_owned(),
            version: "unknown".to_owned(),
            auth_kind: if self.requires_account() {
                ProviderAuthKind::TokenPaste
            } else {
                ProviderAuthKind::None
            },
            deliveries: Vec::new(),
            supports_search: false,
            supports_collections: false,
            capabilities: Vec::new(),
            account_optional: !self.requires_account(),
        }
    }

    fn allowed_hosts(&self) -> Vec<String> {
        // Admin-configured `allowed_hosts` is authoritative when non-empty (and
        // mandatory whenever `proxy_url` is set); never union untrusted plugin
        // `hello.fetch_hosts` on top of an explicit admin allowlist.
        let mut hosts = if !self.entry.allowed_hosts.is_empty() || self.entry.proxy_url.is_some() {
            self.entry.allowed_hosts.clone()
        } else if let Some(hello) = self.client.as_ref().and_then(PluginClient::hello) {
            hello
                .fetch_hosts
                .into_iter()
                .filter(|h| is_valid_host_pattern(h))
                .collect()
        } else {
            Vec::new()
        };
        for extra in &self.entry.extra_hosts {
            if !hosts.iter().any(|e| e.eq_ignore_ascii_case(extra)) {
                hosts.push(extra.clone());
            }
        }
        hosts
    }
}

fn audit_hello_hosts(ctx: &Ctx, entry: &PluginEntry, hello: &PluginHello) {
    let admin_override = !entry.allowed_hosts.is_empty();
    for host in &hello.fetch_hosts {
        if !is_valid_host_pattern(host) {
            log!(
                ctx,
                warn,
                log_events::HOST_OUTSIDE_ALLOWLIST,
                provider = entry.id.as_str(),
                host = host.as_str(),
                reason = "invalid_or_broad_pattern"
            );
            continue;
        }
        if admin_override {
            let probe = host
                .strip_prefix("*.")
                .map_or_else(|| host.clone(), |suffix| format!("sub.{suffix}"));
            if !host_allowed(&probe, &entry.allowed_hosts)
                && !host_allowed(&probe, &entry.extra_hosts)
            {
                log!(
                    ctx,
                    warn,
                    log_events::HOST_OUTSIDE_ALLOWLIST,
                    provider = entry.id.as_str(),
                    host = host.as_str(),
                    reason = "outside_admin_allowlist"
                );
            }
        }
    }
}

/// Snapshot of one provider's status fields for `account_view` and `status`.
pub(crate) struct SlotSummary {
    pub(crate) descriptor: ProviderDescriptor,
    pub(crate) health: ProviderHealth,
    pub(crate) requires_account: bool,
}

/// Registry of all configured external providers and their supervised clients.
#[derive(Default)]
pub(crate) struct SupervisorPool {
    slots: RwLock<BTreeMap<ProviderId, ProviderSlot>>,
}

impl SupervisorPool {
    /// Populate static slots from validated `[providers.plugins.*]` settings.
    pub(crate) fn configure(&self, entries: &[PluginEntry]) {
        let mut guard = self.slots.write().unwrap_or_else(PoisonError::into_inner);
        guard.clear();
        for entry in entries {
            guard.insert(
                entry.id.clone(),
                ProviderSlot {
                    entry: entry.clone(),
                    client: None,
                    fallback_health: ProviderHealth::Starting,
                },
            );
        }
    }

    /// Spawn and handshake every configured plugin, wiring host-bound
    /// `CREDENTIALS_UPDATED` callbacks into the vault.
    pub(crate) async fn start_all(&self, core: &Arc<ProvidersCore>, ctx: &Ctx) {
        let entries: Vec<PluginEntry> = {
            let guard = self.slots.read().unwrap_or_else(PoisonError::into_inner);
            guard.values().map(|slot| slot.entry.clone()).collect()
        };
        for entry in entries {
            let mut cfg = PluginConfig::new(entry.binary.clone(), entry.sha256.clone());
            cfg.expected_provider_id = Some(entry.id.as_str().to_owned());
            cfg.args.clone_from(&entry.args);
            cfg.env.clone_from(&entry.env);
            if let Some(proxy) = &entry.proxy_url
                && !cfg
                    .env
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("TIMBRE_PROXY_URL"))
            {
                cfg.env
                    .push(("TIMBRE_PROXY_URL".to_owned(), proxy.expose().clone()));
            }

            let core_c = Arc::clone(core);
            let ctx_c = ctx.clone();
            let prov_c = entry.id.clone();
            cfg.credentials_hook = Some(Arc::new(move |update: CredentialsUpdate| {
                let core_u = Arc::clone(&core_c);
                let ctx_u = ctx_c.clone();
                let prov_u = prov_c.clone();
                Box::pin(async move {
                    let key_path = core_u.settings()?.key_file.clone();
                    let work_ctx = ctx_u.clone();
                    ctx_u
                        .blocking(move || {
                            core_u.vault.cas_update_credential(
                                &work_ctx,
                                &key_path,
                                &prov_u,
                                &update.account,
                                update.generation,
                                &update.credential,
                            )
                        })
                        .await?
                })
            }));

            match PluginSupervisor::start(ctx.clone(), cfg).await {
                Ok(client) => {
                    if let Some(hello) = client.hello() {
                        audit_hello_hosts(ctx, &entry, &hello);
                    }
                    let mut guard = self.slots.write().unwrap_or_else(PoisonError::into_inner);
                    if let Some(slot) = guard.get_mut(&entry.id) {
                        slot.client = Some(client);
                        slot.fallback_health = ProviderHealth::Ready;
                    }
                }
                Err(err) => {
                    log!(
                        ctx,
                        error,
                        log_events::PROVIDER_FAILED,
                        provider = entry.id.as_str(),
                        code = err.code().as_str(),
                        reason = err.public_message()
                    );
                    let mut guard = self.slots.write().unwrap_or_else(PoisonError::into_inner);
                    if let Some(slot) = guard.get_mut(&entry.id) {
                        slot.client = None;
                        slot.fallback_health = ProviderHealth::Failed;
                    }
                }
            }
        }
    }

    /// Gracefully shut down every supervised plugin child process.
    pub(crate) async fn shutdown_all(&self) {
        let clients: Vec<PluginClient> = {
            let mut guard = self.slots.write().unwrap_or_else(PoisonError::into_inner);
            guard
                .values_mut()
                .filter_map(|slot| slot.client.take())
                .collect()
        };
        for client in clients {
            client.shutdown().await;
        }
    }

    /// Look up the active [`PluginClient`] for `provider`.
    pub(crate) fn client(&self, provider: &ProviderId) -> Fallible<PluginClient> {
        let guard = self.slots.read().unwrap_or_else(PoisonError::into_inner);
        let Some(slot) = guard.get(provider) else {
            return Err(ProvidersFailure::UnknownProvider(provider.as_str().to_owned()).boxed());
        };
        if let Some(client) = &slot.client {
            return Ok(client.clone());
        }
        Err(ProvidersFailure::Unavailable(format!(
            "provider `{}` is {}",
            provider.as_str(),
            slot.fallback_health.as_str()
        ))
        .boxed())
    }

    /// Return whether `provider` is configured and requires a linked user account.
    pub(crate) fn requires_account(&self, provider: &ProviderId) -> Option<bool> {
        self.slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(provider)
            .map(ProviderSlot::requires_account)
    }

    /// Return the effective outbound host allowlist for `provider`.
    pub(crate) fn allowed_hosts(&self, provider: &ProviderId) -> Vec<String> {
        self.slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(provider)
            .map_or_else(Vec::new, ProviderSlot::allowed_hosts)
    }

    /// Return the admin-configured outbound proxy URL for `provider`, if any.
    pub(crate) fn proxy_url(&self, provider: &ProviderId) -> Option<Secret<String>> {
        self.slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(provider)
            .and_then(|slot| slot.entry.proxy_url.clone())
    }

    /// Return synchronous status summaries for all configured providers.
    pub(crate) fn summaries(&self) -> Vec<SlotSummary> {
        self.slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|slot| SlotSummary {
                descriptor: slot.descriptor(),
                health: slot.health(),
                requires_account: slot.requires_account(),
            })
            .collect()
    }

    /// Return one provider's synchronous status summary if configured.
    pub(crate) fn summary(&self, provider: &ProviderId) -> Option<SlotSummary> {
        self.slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(provider)
            .map(|slot| SlotSummary {
                descriptor: slot.descriptor(),
                health: slot.health(),
                requires_account: slot.requires_account(),
            })
    }

    /// Number of configured providers.
    pub(crate) fn len(&self) -> usize {
        self.slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// Kernel-managed background job booting accounts + plugin supervisors and
/// cleanly shutting down child processes on server shutdown.
pub(crate) fn supervise_job(ctx: Ctx) -> BoxFuture<Fallible> {
    Box::pin(async move {
        let holder = crate::state(&ctx)?;
        let core = holder.core();
        let settings = core.settings()?;

        let key_path = settings.key_file.clone();
        let core_boot = Arc::clone(&core);
        let work_ctx = ctx.clone();
        let summaries = ctx
            .blocking(move || core_boot.vault.load_boot_summaries(&work_ctx, &key_path))
            .await??;
        core.accounts.replace_all(summaries);

        core.supervisor.start_all(&core, &ctx).await;
        let configured = u64::try_from(core.supervisor.len()).unwrap_or(u64::MAX);
        log!(ctx, info, log_events::STARTED, configured = configured);

        ctx.shutdown().await;
        core.supervisor.shutdown_all().await;
        Ok(())
    })
}
