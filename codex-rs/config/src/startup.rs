use crate::AbsolutePathBuf;
use crate::AbsolutePathBufGuard;
use crate::ApplicationRequirementsToml;
use crate::ConfigLayerStack;
use crate::ConfigLoadOptions;
use crate::NetworkDomainPermissionToml;
use crate::config_toml::ConfigToml;
use crate::loader::load_config_layers_state;
use crate::types::AuthCredentialsStoreMode;
use codex_features::Feature;
use codex_features::Features;
use codex_file_system::ExecutorFileSystem;
use codex_http_client::DestinationPolicy;
use codex_http_client::HttpClientFactory;
use codex_http_client::OutboundProxyPolicy;
use std::path::Path;
use toml::Value as TomlValue;

/// Partially loaded config plus the layer stack used to derive it.
///
/// This is intended for startup paths that must inspect raw config before a
/// full [`Config`] can be constructed, but still need access to managed
/// requirements loaded with the config layers.
pub struct ConfigTomlLoadResult {
    pub config_toml: ConfigToml,
    pub config_layer_stack: ConfigLayerStack,
}

/// Loads configuration layers without starting the runtime.
pub async fn load_config_toml_with_layer_stack(
    fs: &dyn ExecutorFileSystem,
    codex_home: &Path,
    cwd: Option<&AbsolutePathBuf>,
    cli_overrides: Vec<(String, TomlValue)>,
    options: impl Into<ConfigLoadOptions>,
) -> std::io::Result<ConfigTomlLoadResult> {
    let config_layer_stack = load_config_layers_state(
        fs,
        codex_home,
        cwd.cloned(),
        &cli_overrides,
        options,
        &crate::NoopThreadConfigLoader,
    )
    .await?;

    let merged_toml = config_layer_stack.effective_config();
    let cfg = deserialize_config_toml_with_base(merged_toml, codex_home).map_err(|e| {
        tracing::error!("Failed to deserialize overridden config: {e}");
        e
    })?;

    Ok(ConfigTomlLoadResult {
        config_toml: cfg,
        config_layer_stack,
    })
}

pub fn deserialize_config_toml_with_base(
    root_value: TomlValue,
    config_base_dir: &Path,
) -> std::io::Result<ConfigToml> {
    // This guard ensures that any relative paths that is deserialized into an
    // [AbsolutePathBuf] is resolved against `config_base_dir`.
    let _guard = AbsolutePathBufGuard::new(config_base_dir);
    ConfigToml::try_from(root_value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub fn destination_policy(application: Option<&ApplicationRequirementsToml>) -> DestinationPolicy {
    match application.and_then(|application| application.network.as_ref()) {
        Some(network) if network.enabled => DestinationPolicy::Restricted {
            allowed_hosts: network
                .domains
                .iter()
                .filter(|&(_host, permission)| *permission == NetworkDomainPermissionToml::Allow)
                .map(|(host, _permission)| host.clone())
                .collect(),
        },
        Some(_) | None => DestinationPolicy::Unrestricted,
    }
}

pub fn http_client_factory(features: &Features) -> HttpClientFactory {
    if features.enabled(Feature::RespectSystemProxy) {
        HttpClientFactory::new(OutboundProxyPolicy::RespectSystemProxy)
    } else {
        let factory = HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault);
        if features.enabled(Feature::SystemProxyFallback) {
            factory.with_system_proxy_fallback()
        } else {
            factory
        }
    }
}

pub fn resolve_cli_auth_credentials_store_mode(
    configured: AuthCredentialsStoreMode,
    package_version: &str,
) -> AuthCredentialsStoreMode {
    match (package_version, configured) {
        ("0.0.0", AuthCredentialsStoreMode::Keyring | AuthCredentialsStoreMode::Auto) => {
            AuthCredentialsStoreMode::File
        }
        (_, mode) => mode,
    }
}

pub fn reject_legacy_profile(config: &ConfigToml) -> std::io::Result<()> {
    if let Some(profile) = config.profile.as_deref() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "legacy `profile = \"{profile}\"` config is no longer supported; use `--profile {profile}` with `{profile}.config.toml` instead"
            ),
        ));
    }
    Ok(())
}
