/// Restricts config discovery to the bootstrap endpoint under local application policy.
pub fn bind_bootstrap_auth(
    mut auth: codex_login::AuthConfig,
    local: codex_http_client::NetworkPolicy,
    effective: codex_http_client::NetworkPolicy,
) -> codex_login::AuthConfig {
    let factory = auth
        .auth_route_config
        .http_client_factory()
        .clone()
        .with_network_policy(local.clone());
    let endpoint = codex_backend_client::Client::new(
        auth.chatgpt_base_url
            .as_deref()
            .unwrap_or("https://chatgpt.com/backend-api/"),
        factory.clone(),
    )
    .config_bundle_url();
    auth.auth_route_config = codex_login::AuthRouteConfig::from_http_client_factory(
        factory.clone().with_network_policy(
            local.restrict_to_endpoints(endpoint.parse().into_iter().collect()),
        ),
    )
    .with_local_bootstrap_factory(factory)
    .with_application_network_policy(effective);
    auth
}
