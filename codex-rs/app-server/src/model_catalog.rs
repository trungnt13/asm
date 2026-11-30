//! Loads the model catalog for the current effective provider configuration.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_features::Feature;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_model_provider_info::WireApi;
use codex_model_provider_info::catalog_model_provider_defaults;
use codex_models_manager::ModelOrigin;
use codex_models_manager::manager::RefreshStrategy;
use codex_models_manager::manager::SharedModelsManager;
use codex_protocol::openai_models::InputModality;
use codex_protocol::openai_models::ModelPreset;
use codex_protocol::openai_models::ModelVisibility;
use codex_protocol::openai_models::NativeRuntime;
use tokio::sync::Mutex;

use crate::config_manager::ConfigManager;
use crate::config_manager::StartupConfig;

/// Refreshes catalog routing without changing the routes retained by existing threads.
pub(crate) struct ModelCatalog {
    config_manager: ConfigManager,
    thread_manager: Arc<ThreadManager>,
    startup_cwd: Option<PathBuf>,
    state: Mutex<CatalogState>,
}

#[derive(Clone, Copy)]
enum CatalogReload {
    Picker,
    All,
}

struct CatalogState {
    reload: Option<CatalogReload>,
    config: Arc<Config>,
    models_manager: SharedModelsManager,
}

impl ModelCatalog {
    pub(crate) fn new(
        config_manager: ConfigManager,
        startup_cwd: Option<PathBuf>,
        config: Arc<Config>,
        thread_manager: Arc<ThreadManager>,
    ) -> Self {
        let models_manager = thread_manager.get_models_manager();
        Self {
            config_manager,
            thread_manager,
            startup_cwd,
            state: Mutex::new(CatalogState {
                reload: None,
                config,
                models_manager,
            }),
        }
    }

    /// Reloads catalog configuration on the next read.
    pub(crate) async fn invalidate(&self) {
        self.state.lock().await.reload = Some(CatalogReload::All);
    }

    pub(crate) async fn invalidate_picker(&self, edited_provider: Option<&str>) {
        let mut state = self.state.lock().await;
        if edited_provider == Some(state.config.model_provider_id.as_str()) {
            state.reload = Some(CatalogReload::All);
        } else if state.reload.is_none() {
            state.reload = Some(CatalogReload::Picker);
        }
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "catalog reloads are serialized with account invalidation; model fetching holds no lock"
    )]
    pub(crate) async fn current(&self) -> std::io::Result<(Arc<Config>, SharedModelsManager)> {
        let mut state = self.state.lock().await;
        if let Some(reload) = state.reload {
            // Keep the large config-loading future off callers' stacks.
            let loaded = Box::pin(
                self.config_manager
                    .load_startup_config(self.startup_cwd.clone()),
            )
            .await?;
            let StartupConfig {
                config: fresh,
                used_defaults,
            } = loaded;
            let config = match reload {
                CatalogReload::Picker if used_defaults => {
                    return Ok((Arc::clone(&state.config), Arc::clone(&state.models_manager)));
                }
                CatalogReload::Picker => {
                    // A picker edit must not adopt unrelated active endpoint or auth changes.
                    let mut config = state.config.as_ref().clone();
                    config.model_providers = fresh.model_providers;
                    config.model_providers.insert(
                        config.model_provider_id.clone(),
                        config.model_provider.clone(),
                    );
                    config.model_picker_visibility = fresh.model_picker_visibility;
                    config.load_external_models_json = fresh.load_external_models_json;
                    config
                }
                CatalogReload::All => fresh,
            };
            if config.model_provider_id != state.config.model_provider_id
                || config.model_provider != state.config.model_provider
                || config.model_catalog != state.config.model_catalog
                || config.external_models != state.config.external_models
                || config.load_external_models_json != state.config.load_external_models_json
                || config.features.enabled(Feature::RuntimeAgentInstances)
                    != state
                        .config
                        .features
                        .enabled(Feature::RuntimeAgentInstances)
                || config.runtime_auth_mode != state.config.runtime_auth_mode
            {
                state.models_manager = self.thread_manager.models_manager_for_config(&config);
            }
            self.thread_manager.set_api_key_model_discovery_enabled(
                config.features.enabled(Feature::ApiKeyModelDiscovery),
            );
            state.config = Arc::new(config);
            // Try again on the next access so a temporary fallback cannot pin the provider.
            state.reload = used_defaults.then_some(reload);
        }
        Ok((Arc::clone(&state.config), Arc::clone(&state.models_manager)))
    }

    pub(crate) async fn list_models(
        &self,
        refresh_strategy: RefreshStrategy,
    ) -> std::io::Result<Vec<ModelPreset>> {
        let (config, models_manager) = self.current().await?;
        let models = self
            .list_models_from_snapshot(
                Arc::clone(&config),
                Arc::clone(&models_manager),
                refresh_strategy,
                /*provider_scope*/ None,
            )
            .await?;
        // The periodic worker also refreshes retained Work catalogs. Picker RPCs use
        // list_models_from_snapshot directly and do not wait on other originators.
        if refresh_strategy == RefreshStrategy::Online {
            models_manager
                .refresh_originator_catalogs(config.http_client_factory())
                .await;
        }
        Ok(models)
    }

    pub(crate) async fn list_models_from_snapshot(
        &self,
        config: Arc<Config>,
        models_manager: SharedModelsManager,
        refresh_strategy: RefreshStrategy,
        provider_scope: Option<&str>,
    ) -> std::io::Result<Vec<ModelPreset>> {
        // Keep the existing policy check even for a warm catalog. A policy
        // edit alone must not make the retained provider silently permissible.
        let requirements = self
            .config_manager
            .check_thread_model_provider(&config)
            .await?;
        let previous = config.config_layer_stack.requirements_toml();
        let route_config = if requirements.model_provider != previous.model_provider
            || requirements.model_providers != previous.model_providers
        {
            self.invalidate().await;
            Arc::new(
                self.config_manager
                    .load_latest_config(self.startup_cwd.clone())
                    .await?,
            )
        } else {
            Arc::clone(&config)
        };
        let mut catalog = models_manager
            .model_catalog_with_origins(refresh_strategy, config.http_client_factory())
            .await;
        let external_models = &config.external_models;
        if let Some(entry) = catalog
            .iter()
            .find(|entry| external_models.canonical_model(&entry.slug).is_some())
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "Model selector `{}` is both a configured alias and a catalog model ID. Rename the alias in user config.",
                    entry.slug
                ),
            ));
        }
        let has_bound_catalog = |id: &str| {
            id != OPENAI_PROVIDER_ID
                && (catalog_model_provider_defaults().contains_key(id)
                    || external_models.provider_has_model_bindings(id))
        };
        let active_has_bound_catalog = has_bound_catalog(&config.model_provider_id);
        // OpenAI's picker also exposes external routes. A bound provider selected
        // explicitly supplies only its own routes, not the OpenAI/global picker.
        let bound_scope = provider_scope.filter(|id| has_bound_catalog(id));
        catalog.retain(|entry| {
            let model = entry.slug.as_str();
            if NativeRuntime::for_model(model).is_some() {
                return bound_scope.is_none();
            }
            let provider = if let Some(id) = external_models.provider_for_model(model) {
                if bound_scope.is_some_and(|scope| scope != id) {
                    return false;
                }
                let Ok(provider) = route_config.resolve_catalog_model_provider(id) else {
                    return false;
                };
                provider
            } else {
                // A generic bundled fallback is not a catalog for a bound third-party provider.
                if active_has_bound_catalog && entry.origin == ModelOrigin::Bundled {
                    return false;
                }
                &config.model_provider
            };
            !provider.is_removed_cloud_provider()
                && provider.api_key().is_ok()
                && (provider.wire_api != WireApi::GeminiInteractions
                    || provider.build_header_map().is_ok())
        });
        // Preserve first-party display order ahead of bundled entries, which keep
        // the manager's priority order. Configured and third-party catalogs use priority.
        let use_catalog_order = config.model_provider_id == OPENAI_PROVIDER_ID
            && (config.model_provider.supports_codex_backend_routes()
                || config.model_provider.model_catalog_url.is_some());
        let positions = use_catalog_order.then(|| {
            catalog
                .iter()
                .filter(|entry| entry.origin == ModelOrigin::Provider)
                .enumerate()
                .map(|(index, entry)| (entry.slug.clone(), index))
                .collect::<HashMap<_, _>>()
        });
        let models = catalog
            .into_iter()
            .map(|entry| {
                let mut model = Arc::unwrap_or_clone(entry.model);
                if let Some(visible) = route_config.model_picker_visibility.get(&model.slug) {
                    model.visibility = if *visible {
                        ModelVisibility::List
                    } else {
                        ModelVisibility::Hide
                    };
                }
                model
            })
            .collect();
        let mut presets = models_manager.build_available_models(models);
        if let Some(default) = presets.iter().find(|preset| preset.is_default)
            && !config.allows_implicit_model(&default.model)
        {
            let mut eligible = presets
                .iter()
                .enumerate()
                .filter(|(_, preset)| config.allows_implicit_model(&preset.model));
            let default_index = eligible
                .clone()
                .find(|(_, preset)| preset.show_in_picker)
                .or_else(|| eligible.next())
                .map(|(index, _)| index);
            for (index, preset) in presets.iter_mut().enumerate() {
                preset.is_default = Some(index) == default_index;
            }
        }
        if config.model_provider.wire_api != WireApi::Responses {
            for preset in &mut presets {
                preset.input_modalities = vec![InputModality::Text];
            }
        }
        if let Some(positions) = positions {
            // The manager has filtered the models and marked the default using priority.
            presets
                .sort_by_key(|preset| positions.get(&preset.model).copied().unwrap_or(usize::MAX));
        }
        Ok(presets)
    }
}
