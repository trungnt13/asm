use super::Config;
use codex_model_provider_info::GEMINI_PROVIDER_ID;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_model_provider_info::WireApi;
use codex_model_provider_info::catalog_model_provider_defaults;
use std::io;

/// Resolved execution target for a subagent model selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubagentModelRoute<'a> {
    /// Native runtime (`claude-code/...`, `cursor-agent/...`); owns its own execution.
    NativeRuntime,
    /// HTTP model routed to a concrete configured provider ID.
    Provider(&'a str),
}

impl Config {
    /// OpenAI keeps a global catalog even when a model binds to it.
    pub fn has_bound_model_catalog(&self, provider: &str) -> bool {
        provider != OPENAI_PROVIDER_ID
            && (catalog_model_provider_defaults().contains_key(provider)
                || self.external_models.provider_has_model_bindings(provider))
    }

    /// Configured default HTTP provider before per-session route projections.
    pub(crate) fn base_model_provider_id(&self) -> &str {
        if let Some(required) = self.config_layer_stack.required_model_provider() {
            return required;
        }
        self.config_layer_stack
            .layers_high_to_low()
            .find_map(|layer| {
                (!matches!(layer.name, codex_config::ConfigLayerSource::SessionFlags))
                    .then(|| {
                        layer
                            .config
                            .get("model_provider")
                            .and_then(toml::Value::as_str)
                            .filter(|id| !id.is_empty())
                    })
                    .flatten()
            })
            .unwrap_or(OPENAI_PROVIDER_ID)
    }

    /// Fallback HTTP provider for unbound subagent models when the parent runs on a
    /// catalog-bound third-party provider (e.g. Gemini or Fireworks alongside OpenAI).
    pub(crate) fn subagent_base_provider_id(&self) -> Option<&str> {
        if !self.has_bound_model_catalog(&self.model_provider_id) {
            return None;
        }
        let base_id = self.base_model_provider_id();
        (base_id != self.model_provider_id
            && !self.has_bound_model_catalog(base_id)
            && self
                .resolve_catalog_model_provider(base_id)
                .is_ok_and(|provider| !provider.is_removed_cloud_provider()))
        .then_some(base_id)
    }

    /// Resolves how a subagent model reaches an execution target from this parent config.
    pub(crate) fn resolve_subagent_model_route(
        &self,
        model: &str,
    ) -> io::Result<SubagentModelRoute<'_>> {
        let canonical = self.external_models.canonical_model(model).unwrap_or(model);
        if crate::external_runtime::is_native_model(canonical) {
            return Ok(SubagentModelRoute::NativeRuntime);
        }
        if let Some(provider_id) = self.external_models.provider_for_model(canonical) {
            let provider = self.resolve_catalog_model_provider(provider_id)?;
            if provider.is_removed_cloud_provider() {
                return Err(io::Error::other(format!(
                    "Model provider `{provider_id}` is no longer supported. Configure a different model provider."
                )));
            }
            return Ok(SubagentModelRoute::Provider(provider_id));
        }
        if !self.has_bound_model_catalog(&self.model_provider_id) {
            if self.model_provider.is_removed_cloud_provider() {
                return Err(io::Error::other(format!(
                    "Model provider `{}` is no longer supported. Configure a different model provider.",
                    self.model_provider_id
                )));
            }
            return Ok(SubagentModelRoute::Provider(
                self.model_provider_id.as_str(),
            ));
        }
        if let Some(base_id) = self.subagent_base_provider_id() {
            return Ok(SubagentModelRoute::Provider(base_id));
        }
        Err(io::Error::other(format!(
            "Model `{canonical}` has no binding to provider `{}`; subagents using this catalog-bound provider require a bound model or native runtime. Use a separately configured provider ID for unbound models.",
            self.model_provider_id
        )))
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
        let provider_id = provider_id.to_owned();
        self.switch_routed_model_provider(&provider_id)
    }

    /// Applies explicit external routes, and routes unbound subagent models back to
    /// the configured base HTTP provider when the parent runs on a catalog-bound provider.
    pub(crate) fn apply_subagent_model_provider(&mut self) -> io::Result<()> {
        self.apply_external_model_provider()?;
        if self.model_provider.is_removed_cloud_provider() {
            return Ok(());
        }
        let Some(model) = self.model.as_deref() else {
            return Ok(());
        };
        if let SubagentModelRoute::Provider(provider_id) =
            self.resolve_subagent_model_route(model)?
            && provider_id != self.model_provider_id
        {
            let provider_id = provider_id.to_owned();
            self.switch_routed_model_provider(&provider_id)?;
        }
        Ok(())
    }

    fn switch_routed_model_provider(&mut self, provider_id: &str) -> io::Result<()> {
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
