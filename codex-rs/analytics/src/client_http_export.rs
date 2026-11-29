use super::AnalyticsEventsDestination;
use crate::events::TrackEventsRequest;
use codex_features::RuntimeAuthMode;
use codex_http_client::HttpClientFactory;
use codex_login::CodexAuth;
use codex_runtime_agent_instance::RuntimeAuthSlot;
use http::HeaderMap;
use std::sync::Arc;
use std::time::Duration;

const ANALYTICS_EVENTS_TIMEOUT: Duration = Duration::from_secs(10);

#[tracing::instrument(level = "trace", skip_all)]
pub(super) async fn send(
    auth: &CodexAuth,
    destination: &AnalyticsEventsDestination,
    payload: TrackEventsRequest,
    http_client_factory: &HttpClientFactory,
    product_sku: Option<&str>,
    runtime_auth: Option<&(RuntimeAuthSlot, RuntimeAuthMode)>,
) {
    let Some(url) = destination.url_for_auth(auth) else {
        return;
    };
    if runtime_auth.is_some()
        && let Err(error) = codex_model_provider::validate_runtime_destination(Some(&url))
    {
        tracing::warn!("failed to authenticate events request: {error}");
        return;
    }
    let runtime = match runtime_auth {
        Some((slot, mode)) => {
            let Some(manager) = slot.get() else {
                tracing::warn!("runtime authentication has not been initialized for events");
                return;
            };
            Some((Arc::clone(manager), *mode))
        }
        None => None,
    };
    let headers = match destination {
        AnalyticsEventsDestination::Http {
            api_key_headers, ..
        } if auth.is_api_key_auth() => api_key_headers.clone(),
        _ => HeaderMap::new(),
    };
    let resolved = async {
        let resolved =
            codex_model_provider::auth_provider_for_request(auth, runtime.as_ref(), &headers)
                .await?;
        let factory = resolved.bind_http_client_factory(http_client_factory.clone())?;
        resolved
            .auth
            .apply_auth_headers(headers)
            .await
            .map(|headers| (headers, factory))
    }
    .await;
    let (headers, factory) = match resolved {
        Ok(resolved) => resolved,
        Err(error) => {
            tracing::warn!("failed to authenticate events request: {error}");
            return;
        }
    };
    let client = codex_login::default_client::create_client_for_route_async(
        factory,
        url.clone(),
        codex_http_client::ClientRouteClass::Api,
        codex_login::default_client::ClientRedirectPolicy::Default,
    )
    .await;
    let client = match client {
        Ok(client) => client,
        Err(error) => {
            tracing::warn!(%error, "failed to build events client");
            return;
        }
    };
    let mut request = client
        .post(&url)
        .timeout(ANALYTICS_EVENTS_TIMEOUT)
        .headers(headers)
        .header("Content-Type", "application/json")
        .json(&payload);
    if let Some(product_sku) = product_sku {
        request = request.header("X-OpenAI-Product-Sku", product_sku);
    }
    let response = request.send().await;

    match response {
        Ok(response) if response.status().is_success() => {}
        Ok(response) => {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            tracing::warn!("events failed with status {status}: {body}");
        }
        Err(err) => {
            tracing::warn!("failed to send events request: {err}");
        }
    }
}
