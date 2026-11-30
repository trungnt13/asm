//! Selects advertised model choices without restricting runtime model access.

use super::child_config::MAX_SPAWN_AGENT_MODEL_OVERRIDES;
use super::child_config::model_supports_multi_agent_backend;
use crate::config::Config;
use crate::config::SubagentModelRoute;
use codex_models_manager::bundled_model;
use codex_models_manager::manager::ModelsManager;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ModelPreset;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::MultiAgentVersion;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;

pub(crate) fn advertised_models<'a>(
    models: &'a [ModelPreset],
    version: MultiAgentVersion,
    configured: Option<&[String]>,
) -> Result<Vec<&'a ModelPreset>, String> {
    if version.uses_v2_runtime()
        && let Some(configured) = configured
    {
        let mut selected = Vec::new();
        for id in configured {
            let model = models
                .iter()
                .find(|model| model.model == *id && model_supports_multi_agent_backend(model, version))
                .ok_or_else(|| {
                    let id = id.chars().take(128).collect::<String>();
                    format!(
                        "Invalid subagent_model_list: model `{id}` is not loaded or does not support spawning."
                    )
                })?;
            if !selected.contains(&model) {
                selected.push(model);
            }
        }
        selected.truncate(MAX_SPAWN_AGENT_MODEL_OVERRIDES);
        return Ok(selected);
    }
    Ok(models
        .iter()
        .filter(|model| model.show_in_picker)
        .filter(|model| model_supports_multi_agent_backend(model, version))
        .take(MAX_SPAWN_AGENT_MODEL_OVERRIDES)
        .collect())
}

pub(crate) const CONTEXT_WINDOW_SCOPE: &str = "Context windows in tokens, before role overrides.";

pub(crate) fn subagent_catalog_enabled(config: &Config, version: MultiAgentVersion) -> bool {
    version.uses_v2_runtime()
        && (config.include_model_catalog_in_spawn_agent_list
            || config.multi_agent_v2.subagent_model_list.is_some())
        && config.multi_agent_v2.expose_spawn_agent_model_overrides
        && !config.multi_agent_v2.disable_native_tools
}

pub(crate) fn turn_model_catalog(
    manager: &dyn ModelsManager,
    mut active_models: Vec<ModelInfo>,
    base_catalog: Option<(&dyn ModelsManager, Vec<ModelInfo>)>,
    config: &Config,
    version: MultiAgentVersion,
) -> (Vec<ModelPreset>, Arc<HashMap<String, String>>) {
    let base_provider = base_catalog
        .as_ref()
        .and_then(|_| config.subagent_base_provider())
        .map(|(id, _)| id);
    active_models.retain(
        |info| match config.resolve_subagent_model_route(&info.slug) {
            Ok(SubagentModelRoute::Provider(id)) => Some(id) != base_provider,
            Ok(SubagentModelRoute::NativeRuntime) => true,
            Ok(SubagentModelRoute::BaseProvider(_)) | Err(_) => false,
        },
    );
    if !subagent_catalog_enabled(config, version) {
        return (
            manager.build_available_models(active_models),
            Arc::default(),
        );
    }

    let mut base_catalog = base_catalog;
    if let Some((_, base_models)) = &mut base_catalog {
        let active_ids: HashSet<_> = active_models
            .iter()
            .map(|info| info.slug.as_str())
            .collect();
        base_models.retain(
            |info| match config.resolve_subagent_model_route(&info.slug) {
                Ok(SubagentModelRoute::BaseProvider(_)) => true,
                Ok(SubagentModelRoute::Provider(id)) => Some(id) == base_provider,
                Ok(SubagentModelRoute::NativeRuntime) => !active_ids.contains(info.slug.as_str()),
                Err(_) => false,
            },
        );
    }
    let metadata = active_models
        .iter()
        .chain(base_catalog.iter().flat_map(|(_, models)| models))
        .map(|info| {
            let window =
                info.usable_context_window_with_override(configured_window(config, &info.slug));
            (info.slug.clone(), (info.priority, window))
        })
        .collect::<HashMap<_, _>>();
    let mut presets = manager.build_available_models(active_models);
    if let Some((base_manager, base_models)) = base_catalog {
        presets.extend(base_manager.build_available_models(base_models));
        presets.sort_by_key(|model| metadata.get(&model.model).map(|(priority, _)| *priority));
        ModelPreset::mark_default_by_picker_visibility(&mut presets);
    }
    if !config.include_model_catalog_in_spawn_agent_list {
        return (presets, Arc::default());
    }
    let windows = advertised_models(
        &presets,
        version,
        config.multi_agent_v2.subagent_model_list.as_deref(),
    )
    .unwrap_or_default()
    .into_iter()
    .map(|model| {
        (
            model.model.clone(),
            resolved_context_window_label(
                config,
                &model.model,
                metadata.get(&model.model).and_then(|(_, window)| *window),
                base_provider,
            ),
        )
    })
    .collect();
    (presets, Arc::new(windows))
}

fn configured_window(config: &Config, model: &str) -> Option<i64> {
    config
        .subagent_model_context_windows
        .get(model)
        .copied()
        .or_else(|| config.inherited_subagent_context_window())
}

pub(crate) fn context_window_label<'a>(windows: &'a HashMap<String, String>, id: &str) -> &'a str {
    windows.get(id).map_or("Context: unknown.", String::as_str)
}

fn resolved_context_window_label(
    config: &Config,
    id: &str,
    active_window: Option<i64>,
    base_provider: Option<&str>,
) -> String {
    let external = &config.external_models;
    let model = external.canonical_model(id).unwrap_or(id);
    match config.resolve_subagent_model_route(model) {
        Ok(SubagentModelRoute::NativeRuntime) => match NativeRuntime::for_model(model) {
            Some((NativeRuntime::ClaudeCode, _)) => config
                .subagent_model_context_windows
                .get(model)
                .map_or_else(
                    || "Context: runtime-managed.".to_string(),
                    |tokens| format!("Claude auto-compaction setting: {tokens}."),
                ),
            Some((NativeRuntime::CursorAgent, _)) => "Context: runtime-managed.".to_string(),
            None => "Context: unknown.".to_string(),
        },
        Ok(SubagentModelRoute::Provider(provider_id))
            if provider_id != config.model_provider_id
                && Some(provider_id) != base_provider
                && config.model_catalog.is_none() =>
        {
            let tokens = if config
                .resolve_catalog_model_provider(provider_id)
                .is_ok_and(|provider| provider.model_catalog_url.is_none())
            {
                bundled_model(model).and_then(|metadata| {
                    metadata.usable_context_window_with_override(configured_window(config, model))
                })
            } else {
                None
            };
            context_window_text(tokens)
        }
        Ok(SubagentModelRoute::Provider(_) | SubagentModelRoute::BaseProvider(_)) => {
            context_window_text(active_window)
        }
        Err(_) => "Context: unknown.".to_string(),
    }
}

fn context_window_text(tokens: Option<i64>) -> String {
    tokens.filter(|tokens| *tokens > 0).map_or_else(
        || "Context: unknown.".to_string(),
        |tokens| format!("Context: {tokens}."),
    )
}
