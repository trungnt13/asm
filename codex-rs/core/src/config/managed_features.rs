use std::collections::BTreeMap;

use codex_config::ConfigLayerSource;
use codex_config::ConfigLayerStack;
use codex_config::Constrained;
use codex_config::ConstrainedWithSource;
use codex_config::ConstraintResult;
use codex_config::FeatureRequirementsToml;
use codex_config::Sourced;

use codex_config::config_toml::ConfigToml;
use codex_config::startup_features::normalize_candidate;
use codex_config::startup_features::parse_feature_requirements;
pub(crate) use codex_config::startup_features::resolve_runtime_auth_mode;
pub(crate) use codex_config::startup_features::validate_explicit_feature_settings_in_config_toml;
use codex_config::startup_features::validate_pinned_features;
use codex_config::startup_features::validate_pinned_features_constraint;
use codex_features::Feature;
use codex_features::FeatureConfigSource;
use codex_features::FeatureOverrides;
use codex_features::Features;
use codex_features::feature_for_key;

/// A project's explicit opt-in replaces only a strictly lower-priority V1 opt-out.
pub(super) fn project_overrides_legacy_subagent_opt_out(layers: &ConfigLayerStack) -> bool {
    let mut project_enabled = false;
    for layer in layers.layers_high_to_low() {
        if let Some(features) = layer.config.get("features").and_then(toml::Value::as_table)
            && features.iter().any(|(key, enabled)| {
                enabled.as_bool() == Some(false) && feature_for_key(key) == Some(Feature::Collab)
            })
        {
            return project_enabled;
        }
        if matches!(layer.name, ConfigLayerSource::Project { .. })
            && layer
                .config
                .get("agents")
                .and_then(|agents| agents.get("enabled"))
                .and_then(toml::Value::as_bool)
                == Some(true)
        {
            project_enabled = true;
        }
    }
    false
}

/// Wrapper around [`Features`] which enforces constraints defined in
/// `FeatureRequirementsToml` and provides normalization to ensure constraints
/// are satisfied. Constraints are enforced on construction and mutation of
/// `ManagedFeatures`.
#[derive(Debug, Clone, PartialEq)]
pub struct ManagedFeatures {
    value: ConstrainedWithSource<Features>,
    pinned_features: BTreeMap<Feature, bool>,
}

impl Default for ManagedFeatures {
    fn default() -> Self {
        Self {
            value: ConstrainedWithSource::new(
                Constrained::allow_any(Features::default()),
                /*source*/ None,
            ),
            pinned_features: BTreeMap::new(),
        }
    }
}

impl ManagedFeatures {
    pub(crate) fn from_configured(
        configured_features: Features,
        feature_requirements: Option<Sourced<FeatureRequirementsToml>>,
    ) -> std::io::Result<Self> {
        Self::from_configured_with_optional_warnings(
            configured_features,
            feature_requirements,
            /*startup_warnings*/ None,
        )
    }

    /// Applies managed feature requirements and dependency normalization to
    /// configured features, collecting warnings for unsupported requirements.
    pub fn from_configured_with_warnings(
        configured_features: Features,
        feature_requirements: Option<Sourced<FeatureRequirementsToml>>,
        startup_warnings: &mut Vec<String>,
    ) -> std::io::Result<Self> {
        Self::from_configured_with_optional_warnings(
            configured_features,
            feature_requirements,
            Some(startup_warnings),
        )
    }

    fn from_configured_with_optional_warnings(
        configured_features: Features,
        feature_requirements: Option<Sourced<FeatureRequirementsToml>>,
        startup_warnings: Option<&mut Vec<String>>,
    ) -> std::io::Result<Self> {
        let (pinned_features, source) = match feature_requirements {
            Some(Sourced {
                value: feature_requirements,
                source,
            }) => (
                parse_feature_requirements(feature_requirements, &source, startup_warnings),
                Some(source),
            ),
            None => (BTreeMap::new(), None),
        };

        let normalized_features = normalize_candidate(configured_features, &pinned_features);
        validate_pinned_features(&normalized_features, &pinned_features, source.as_ref())?;
        Ok(Self {
            value: ConstrainedWithSource::new(Constrained::allow_any(normalized_features), source),
            pinned_features,
        })
    }

    pub fn get(&self) -> &Features {
        self.value.get()
    }

    pub(crate) fn required_value(&self, feature: Feature) -> Option<bool> {
        self.pinned_features.get(&feature).copied()
    }

    fn normalize_and_validate(&self, candidate: Features) -> ConstraintResult<Features> {
        let normalized = normalize_candidate(candidate, &self.pinned_features);
        self.value.can_set(&normalized)?;
        validate_pinned_features_constraint(
            &normalized,
            &self.pinned_features,
            self.value.source.as_ref(),
        )?;
        Ok(normalized)
    }

    pub fn can_set(&self, candidate: &Features) -> ConstraintResult<()> {
        self.normalize_and_validate(candidate.clone()).map(|_| ())
    }

    pub fn set(&mut self, candidate: Features) -> ConstraintResult<()> {
        let normalized = self.normalize_and_validate(candidate)?;
        self.value.value.set(normalized)
    }

    pub fn set_enabled(&mut self, feature: Feature, enabled: bool) -> ConstraintResult<()> {
        let mut next = self.get().clone();
        next.set_enabled(feature, enabled);
        self.set(next)
    }

    /// Refresh ordinary MCP feature values and pins without changing session-static features.
    pub(crate) fn refresh_mcp_features(&mut self, next: &Self) -> ConstraintResult<()> {
        let mut refreshed = self.clone();
        let mut values = self.get().clone();
        for feature in [
            Feature::EnableMcpApps,
            Feature::McpConnectionSharing,
            Feature::McpSharedReplCwd,
            Feature::McpLazyStdioStartup,
            Feature::SecretAuthStorage,
            Feature::McpOAuthRefreshCoordination,
        ] {
            values.set_enabled(feature, next.enabled(feature));
            if let Some(enabled) = next.required_value(feature) {
                refreshed.pinned_features.insert(feature, enabled);
            } else {
                refreshed.pinned_features.remove(&feature);
            }
        }
        refreshed.value.source = next.value.source.clone().or(refreshed.value.source);
        refreshed.set(values)?;
        *self = refreshed;
        Ok(())
    }

    pub fn enable(&mut self, feature: Feature) -> ConstraintResult<()> {
        self.set_enabled(feature, /*enabled*/ true)
    }

    pub fn disable(&mut self, feature: Feature) -> ConstraintResult<()> {
        self.set_enabled(feature, /*enabled*/ false)
    }
}

/// Only available for tests to ensure `ManagedFeatures` is constructed with
/// any required constraints taken into account.
#[cfg(test)]
impl From<Features> for ManagedFeatures {
    fn from(features: Features) -> Self {
        Self {
            value: ConstrainedWithSource::new(
                Constrained::allow_any(features),
                /*source*/ None,
            ),
            pinned_features: BTreeMap::new(),
        }
    }
}

impl std::ops::Deref for ManagedFeatures {
    type Target = Features;

    fn deref(&self) -> &Self::Target {
        self.get()
    }
}

pub(super) fn resolve_managed_features_for_config_toml(
    cfg: &ConfigToml,
    feature_requirements: Option<&Sourced<FeatureRequirementsToml>>,
) -> std::io::Result<ManagedFeatures> {
    let configured_features = Features::from_sources(
        FeatureConfigSource {
            features: cfg.features.as_ref(),
            experimental_use_unified_exec_tool: cfg.experimental_use_unified_exec_tool,
        },
        FeatureConfigSource::default(),
        FeatureOverrides::default(),
    );
    ManagedFeatures::from_configured(configured_features, feature_requirements.cloned())
}
