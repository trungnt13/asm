use super::Config;
use codex_model_provider_info::GEMINI_PROVIDER_ID;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_model_provider_info::WireApi;
use codex_model_provider_info::catalog_model_provider_defaults;
use std::io;

impl Config {
    /// OpenAI keeps a global catalog even when a model binds to it.
    pub fn has_bound_model_catalog(&self, provider: &str) -> bool {
        provider != OPENAI_PROVIDER_ID
            && (catalog_model_provider_defaults().contains_key(provider)
                || self.external_models.provider_has_model_bindings(provider))
    }

    /// An implicit model selection must stay on the provider already selected for the thread.
    pub fn allows_implicit_model(&self, model: &str) -> bool {
        !crate::external_runtime::is_native_model(model)
            && self
                .external_models
                .provider_for_model(model)
                .is_none_or(|provider| provider == self.model_provider_id)
    }

    pub(crate) fn validate_external_subagent_model(&self) -> io::Result<()> {
        let provider = self.model_provider_id.as_str();
        if self.has_bound_model_catalog(provider)
            && !self.model.as_deref().is_some_and(|model| {
                crate::external_runtime::is_native_model(model)
                    || self.external_models.provider_for_model(model) == Some(provider)
            })
        {
            let model = self.model.as_deref().unwrap_or("<default>");
            return Err(io::Error::other(format!(
                "Model `{model}` has no binding to provider `{provider}`; subagents using this catalog-bound provider require a bound model or native runtime. Use a separately configured provider ID for unbound models."
            )));
        }
        Ok(())
    }

    pub fn apply_external_model_provider(&mut self) -> io::Result<()> {
        if self.model_provider.is_removed_cloud_provider() {
            return Ok(());
        }
        if let Some(model) = self
            .model
            .as_deref()
            .and_then(|model| self.external_models.canonical_model(model))
        {
            self.model = Some(model.to_owned());
        }
        let Some(provider_id) = self
            .model
            .as_deref()
            .and_then(|model| self.external_models.provider_for_model(model))
        else {
            return Ok(());
        };
        let provider = self.resolve_catalog_model_provider(provider_id)?.clone();
        let projected = toml::toml! {
            model = (self.model.as_deref().unwrap_or_default())
            model_provider = provider_id
        };
        let effective = self.config_layer_stack.effective_config();
        if projected
            .iter()
            .any(|(key, value)| effective.get(key) != Some(value))
        {
            let mut layers: Vec<_> = self
                .config_layer_stack
                .all_layers_low_to_high()
                .cloned()
                .collect();
            let layer = codex_config::ConfigLayerEntry::new(
                codex_config::ConfigLayerSource::SessionFlags,
                toml::Value::Table(projected),
            );
            let index = layers.partition_point(|existing| existing.name <= layer.name);
            layers.insert(index, layer);
            self.config_layer_stack = codex_config::ConfigLayerStack::new(
                layers,
                self.config_layer_stack.requirements().clone(),
                self.config_layer_stack.requirements_toml().clone(),
            )?
            .with_cloud_config_binding(self.config_layer_stack.cloud_config_binding().cloned())
            .with_mcp_ema_cancellation(self.config_layer_stack.mcp_ema_cancellation().clone())
            .with_applied_config_server(self.config_layer_stack.applied_config_server().cloned())
            .with_user_and_project_exec_policy_rules_ignored(
                self.config_layer_stack
                    .ignore_user_and_project_exec_policy_rules(),
            );
        }
        if self.model_provider_id != provider_id {
            self.pre_route_model_provider
                .get_or_insert_with(|| self.model_provider.clone());
        }
        self.model_provider_id = provider_id.to_owned();
        self.model_provider = provider;
        Ok(())
    }

    /// Resolves the provider of a bundled model using the same rules as model selection.
    pub fn resolve_catalog_model_provider(
        &self,
        provider_id: &str,
    ) -> io::Result<&ModelProviderInfo> {
        if self
            .config_layer_stack
            .required_model_provider()
            .is_some_and(|required| required != provider_id)
        {
            return Err(io::Error::other(
                "Selected model conflicts with the required model provider",
            ));
        }
        let provider = self.model_providers.get(provider_id).ok_or_else(|| {
            io::Error::other(format!("Model provider `{provider_id}` is not configured"))
        })?;
        if provider_id == GEMINI_PROVIDER_ID && provider.wire_api != WireApi::GeminiInteractions {
            return Err(io::Error::other(format!(
                "Model provider `{provider_id}` must use `wire_api = \"gemini_interactions\"` for this model"
            )));
        }
        if provider_id != GEMINI_PROVIDER_ID && provider.wire_api == WireApi::GeminiInteractions {
            return Err(io::Error::other(format!(
                "Gemini Interactions model routes must use `model_provider = \"{GEMINI_PROVIDER_ID}\"`"
            )));
        }
        Ok(provider)
    }
}
