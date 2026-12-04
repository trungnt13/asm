use crate::config::Config;
use codex_features::Feature;
use codex_login::default_client::originator;
use codex_otel::OtelProvider;
use std::error::Error;

/// Build an OpenTelemetry provider from the app Config.
///
/// Returns `None` when OTEL export is disabled.
pub fn build_provider(
    config: &Config,
    service_version: &str,
    service_name_override: Option<&str>,
    default_analytics_enabled: bool,
) -> Result<Option<OtelProvider>, Box<dyn Error>> {
    let originator = originator();
    codex_exec_server::startup_telemetry::build_provider(
        &config.otel,
        codex_exec_server::startup_telemetry::ProviderSettings {
            managed_otel: config
                .config_layer_stack
                .requirements_toml()
                .otel
                .as_deref(),
            codex_home: &config.codex_home,
            http_client_factory: config.http_client_factory(),
            service_name: service_name_override.unwrap_or(originator.value.as_str()),
            service_version,
            analytics_enabled: config.analytics_enabled,
            default_analytics_enabled,
            runtime_metrics: config.features.enabled(Feature::RuntimeMetrics),
        },
    )
}

pub fn record_process_start(otel: Option<&OtelProvider>, originator: &str) {
    let Some(metrics) = otel.and_then(OtelProvider::metrics) else {
        return;
    };
    let _ = codex_otel::record_process_start_once(metrics, originator);
}

pub fn install_sqlite_telemetry(otel: Option<&OtelProvider>, originator: &str) {
    let Some(metrics) = otel.and_then(OtelProvider::metrics) else {
        return;
    };
    let telemetry = codex_rollout::sqlite_telemetry_recorder(metrics.clone(), originator);
    let _ = codex_state::install_process_db_telemetry(telemetry);
}
