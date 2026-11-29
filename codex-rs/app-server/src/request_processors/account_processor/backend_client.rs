//! Build account API clients from the latest config and captured account authority.

use super::*;
use codex_http_client::ClientRouteClass;
use codex_http_client::CustomCaCacheFingerprint;
use codex_http_client::HttpClientFactory;
use codex_http_client::RouteAwareClientPool;
use codex_http_client::custom_ca_cache_fingerprint_async;
use codex_login::AuthOwner;
use futures::future::BoxFuture;

#[derive(PartialEq, Eq)]
struct BackendHttpPoolKey {
    factory: HttpClientFactory,
    base_url: String,
    auth_owner: Option<AuthOwner>,
    runtime_id: Option<String>,
    ca_fingerprint: CustomCaCacheFingerprint,
}

pub(super) struct CachedBackendHttpPool {
    key: BackendHttpPoolKey,
    pool: RouteAwareClientPool,
}

impl AccountRequestProcessor {
    // Keep config loading and runtime bootstrap out of request-handler future types.
    #[inline(never)]
    pub(super) fn backend_client<'a>(
        &'a self,
        auth: &'a CodexAuth,
        http_client_factory: HttpClientFactory,
    ) -> BoxFuture<'a, Result<BackendClient, JSONRPCErrorError>> {
        Box::pin(async move {
            let config = self.load_latest_config().await;
            let runtime = self
                .thread_manager
                .runtime_auth_for_config(&config)
                .map_err(|error| internal_error(error.to_string()))?;
            let base_url = config.chatgpt_base_url;
            let fallback_owner = self.auth_manager.auth_owner_for(auth);
            let ca_fingerprint = if http_client_factory.retains_untracked_os_default_proxy() {
                None
            } else {
                custom_ca_cache_fingerprint_async().await
            };
            BackendClient::from_auth_with_runtime_and_pool(
                base_url.clone(),
                auth,
                http_client_factory,
                runtime.as_ref(),
                /*headers*/ &Default::default(),
                |bound_factory, client_auth| {
                    let mut cached = self.backend_http_pool.lock().unwrap_or_else(|error| {
                        panic!("account backend HTTP pool lock should not be poisoned: {error}")
                    });
                    let Some(ca_fingerprint) = (!bound_factory.retains_untracked_os_default_proxy())
                        .then_some(ca_fingerprint)
                        .flatten()
                    else {
                        *cached = None;
                        return RouteAwareClientPool::with_chatgpt_cloudflare_cookies_without_request_logging(
                            bound_factory.clone(),
                            ClientRouteClass::Api,
                        );
                    };
                    let key = BackendHttpPoolKey {
                        factory: bound_factory.clone(),
                        base_url,
                        auth_owner: client_auth.runtime_auth_owner().or(fallback_owner),
                        runtime_id: client_auth.runtime_id().map(str::to_owned),
                        ca_fingerprint,
                    };
                    if let Some(cached) = cached.as_ref()
                        && cached.key == key
                    {
                        return cached.pool.clone();
                    }
                    let pool =
                        RouteAwareClientPool::with_chatgpt_cloudflare_cookies_without_request_logging(
                            bound_factory.clone(),
                            ClientRouteClass::Api,
                        );
                    *cached = Some(CachedBackendHttpPool {
                        key,
                        pool: pool.clone(),
                    });
                    pool
                },
            )
            .await
            .map_err(|error| internal_error(error.to_string()))
        })
    }
}
