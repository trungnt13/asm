use crate::AuthConfig;
use crate::AuthKeyringBackendKind;
use crate::AuthRouteConfig;
use codex_config::startup::ConfigTomlLoadResult;
use codex_features::Feature;
use codex_features::Features;
use std::path::Path;

pub fn auth_keyring_backend_kind(features: &Features) -> AuthKeyringBackendKind {
    if features.enabled(Feature::SecretAuthStorage) {
        AuthKeyringBackendKind::Secrets
    } else {
        AuthKeyringBackendKind::Direct
    }
}

/// Validates authentication settings before fetching cloud configuration.

pub fn bootstrap_auth_config(
    codex_home: &Path,
    bootstrap_config: &ConfigTomlLoadResult,
) -> std::io::Result<AuthConfig> {
    let features = codex_config::startup_features::resolve_startup_features(
        &bootstrap_config.config_toml,
        bootstrap_config
            .config_layer_stack
            .requirements()
            .feature_requirements
            .as_ref(),
    )?;
    let auth = auth_config_for_startup(codex_home, bootstrap_config, &features);
    auth.validate()?;
    Ok(auth)
}

/// Keeps account policy separate from the local executor’s network policy.
pub fn auth_config_for_startup(
    codex_home: &Path,
    loaded: &ConfigTomlLoadResult,
    features: &Features,
) -> AuthConfig {
    let config = &loaded.config_toml;
    let requirements = loaded.config_layer_stack.requirements();
    // Empty legacy workspace settings mean unrestricted, not an empty allowlist.
    let forced_chatgpt_workspace_id = config
        .forced_chatgpt_workspace_id
        .clone()
        .map(|workspaces| {
            workspaces
                .into_vec()
                .into_iter()
                .map(|workspace| workspace.trim().to_string())
                .filter(|workspace| !workspace.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|workspaces| !workspaces.is_empty());
    let mut auth_config = AuthConfig {
        codex_home: codex_home.to_path_buf(),
        auth_credentials_store_mode: config.cli_auth_credentials_store.unwrap_or_default(),
        keyring_backend_kind: auth_keyring_backend_kind(features),
        forced_login_method: config.forced_login_method,
        chatgpt_base_url: config.chatgpt_base_url.clone(),
        forced_chatgpt_workspace_id,
        managed_auth_policy: requirements.managed_auth_policy(),
        auth_route_config: AuthRouteConfig::from_http_client_factory(
            codex_config::startup::http_client_factory(features),
        ),
    };
    if let Some(required) = requirements.cli_auth_credentials_store.as_ref() {
        auth_config.auth_credentials_store_mode = required.value;
    }
    if let Some(required) = requirements.chatgpt_base_url.as_ref() {
        auth_config.chatgpt_base_url = Some(required.value.clone());
    }
    auth_config
}
