use codex_config::OtelRequirementsToml;
use codex_config::types::OtelExporterKind as Kind;
use codex_config::types::OtelHttpProtocol as Protocol;
use codex_http_client::HttpClientFactory;
use codex_otel::OtelExporter;
use codex_otel::OtelHeadersHelper;
use codex_otel::OtelHttpProtocol;
use codex_otel::OtelProvider;
use codex_otel::OtelSettings;
use codex_otel::OtelTlsConfig as OtelTlsSettings;
use std::error::Error;
use std::num::NonZeroU64;
use std::path::Path;
use std::time::Duration;

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fmt::Display;

use codex_config::types::DEFAULT_OTEL_ENVIRONMENT;
use codex_config::types::OtelConfig;
use codex_config::types::OtelConfigToml;
use codex_config::types::OtelExporterKind;

pub fn resolve_config(config: OtelConfigToml, startup_warnings: &mut Vec<String>) -> OtelConfig {
    let log_user_prompt = config.log_user_prompt.unwrap_or(false);
    let environment = config
        .environment
        .unwrap_or_else(|| DEFAULT_OTEL_ENVIRONMENT.to_string());
    let exporter = config.exporter.unwrap_or(OtelExporterKind::None);
    // OTLP HTTP endpoints are signal-specific in our config, so enabling log
    // export must not implicitly send spans to a /v1/logs endpoint.
    let trace_exporter = config.trace_exporter.unwrap_or(OtelExporterKind::None);
    let metrics_exporter = config.metrics_exporter.unwrap_or(OtelExporterKind::None);
    // Provider initialization installs process-global OTEL state. Sanitize
    // user-editable trace metadata here so malformed config is reported as a
    // startup warning instead of making startup fail.
    let span_attributes = resolve_span_attributes(config.span_attributes, startup_warnings);
    let tracestate = resolve_tracestate(config.tracestate, startup_warnings);

    OtelConfig {
        headers_helper: config.headers_helper,
        headers_helper_refresh_interval_ms: config.headers_helper_refresh_interval_ms,
        tool_result: config.tool_result.unwrap_or_default(),
        log_sse_deltas: config.log_sse_deltas.unwrap_or(true),
        log_user_prompt,
        log_agent_responses: config.log_agent_responses.unwrap_or(false),
        log_guardian_assessments: config.log_guardian_assessments.unwrap_or(false),
        environment,
        exporter,
        trace_exporter,
        metrics_exporter,
        span_attributes,
        tracestate,
    }
}

fn resolve_span_attributes(
    span_attributes: Option<HashMap<String, String>>,
    startup_warnings: &mut Vec<String>,
) -> HashMap<String, String> {
    let Some(span_attributes) = span_attributes else {
        return HashMap::new();
    };

    let mut valid_attributes = HashMap::new();
    for (key, value) in span_attributes {
        let attribute = HashMap::from([(key.clone(), value.clone())]);
        if let Err(err) = codex_otel::validate_span_attributes(&attribute) {
            push_invalid_config_warning("otel.span_attributes", err, startup_warnings);
            continue;
        }
        valid_attributes.insert(key, value);
    }

    valid_attributes
}

fn resolve_tracestate(
    tracestate: Option<BTreeMap<String, BTreeMap<String, String>>>,
    startup_warnings: &mut Vec<String>,
) -> BTreeMap<String, BTreeMap<String, String>> {
    let Some(tracestate) = tracestate else {
        return BTreeMap::new();
    };

    let mut valid_entries = BTreeMap::new();
    for (member_key, fields) in tracestate {
        let fields = resolve_tracestate_member_fields(&member_key, fields, startup_warnings);
        if fields.is_empty() {
            continue;
        }
        if let Err(err) = codex_otel::validate_tracestate_member(&member_key, &fields) {
            push_invalid_config_warning("otel.tracestate", err, startup_warnings);
            continue;
        }
        valid_entries.insert(member_key, fields);
    }

    // Tracestate members can be valid individually while the combined W3C
    // tracestate header is not, so validate the filtered set before handing it
    // to provider initialization.
    if let Err(err) = codex_otel::validate_tracestate_entries(&valid_entries) {
        push_invalid_config_warning("otel.tracestate", err, startup_warnings);
        return BTreeMap::new();
    }

    valid_entries
}

fn resolve_tracestate_member_fields(
    member_key: &str,
    fields: BTreeMap<String, String>,
    startup_warnings: &mut Vec<String>,
) -> BTreeMap<String, String> {
    let mut valid_fields = BTreeMap::new();
    for (field_key, value) in fields {
        let field = BTreeMap::from([(field_key.clone(), value.clone())]);
        if let Err(err) = codex_otel::validate_tracestate_member(member_key, &field) {
            push_invalid_config_warning("otel.tracestate", err, startup_warnings);
            continue;
        }
        valid_fields.insert(field_key, value);
    }
    valid_fields
}

fn push_invalid_config_warning(
    config_key: &str,
    err: impl Display,
    startup_warnings: &mut Vec<String>,
) {
    let message = format!("Ignoring invalid `{config_key}` config: {err}");
    tracing::warn!("{message}");
    startup_warnings.push(message);
}

const DEFAULT_HEADERS_HELPER_REFRESH_INTERVAL_MS: u64 = 29 * 60 * 1_000;

pub struct ProviderSettings<'a> {
    pub managed_otel: Option<&'a OtelRequirementsToml>,
    pub codex_home: &'a Path,
    pub http_client_factory: HttpClientFactory,
    pub service_name: &'a str,
    pub service_version: &'a str,
    pub analytics_enabled: Option<bool>,
    pub default_analytics_enabled: bool,
    pub runtime_metrics: bool,
}

pub fn build_provider(
    config: &OtelConfig,
    settings: ProviderSettings<'_>,
) -> Result<Option<OtelProvider>, Box<dyn Error>> {
    let to_otel_exporter = |kind: &Kind| match kind {
        Kind::None => OtelExporter::None,
        Kind::Statsig => OtelExporter::Statsig,
        Kind::OtlpHttp {
            endpoint,
            headers,
            protocol,
            tls,
        } => {
            let protocol = match protocol {
                Protocol::Json => OtelHttpProtocol::Json,
                Protocol::Binary => OtelHttpProtocol::Binary,
            };

            OtelExporter::OtlpHttp {
                endpoint: endpoint.clone(),
                headers: headers
                    .iter()
                    .map(|(name, value)| (name.clone(), value.as_str().to_owned()))
                    .collect(),
                protocol,
                tls: tls.as_ref().map(|config| OtelTlsSettings {
                    ca_certificate: config.ca_certificate.clone(),
                    client_certificate: config.client_certificate.clone(),
                    client_private_key: config.client_private_key.clone(),
                }),
            }
        }
        Kind::OtlpGrpc {
            endpoint,
            headers,
            tls,
        } => OtelExporter::OtlpGrpc {
            endpoint: endpoint.clone(),
            headers: headers
                .iter()
                .map(|(name, value)| (name.clone(), value.as_str().to_owned()))
                .collect(),
            tls: tls.as_ref().map(|config| OtelTlsSettings {
                ca_certificate: config.ca_certificate.clone(),
                client_certificate: config.client_certificate.clone(),
                client_private_key: config.client_private_key.clone(),
            }),
        },
    };

    let exporter = to_otel_exporter(&config.exporter);
    let trace_exporter = to_otel_exporter(&config.trace_exporter);
    // Analytics consent controls the built-in exporter, not explicit OTLP collectors.
    let metrics_exporter = if matches!(config.metrics_exporter, Kind::Statsig)
        && !settings
            .analytics_enabled
            .unwrap_or(settings.default_analytics_enabled)
    {
        OtelExporter::None
    } else {
        to_otel_exporter(&config.metrics_exporter)
    };

    let managed_otel = settings.managed_otel;
    let helper_targets =
        managed_otel.map(codex_config::OtelRequirementsToml::headers_helper_targets);
    let headers_helper = config
        .headers_helper
        .as_ref()
        .map(|command| OtelHeadersHelper {
            command: command.clone(),
            codex_home: settings.codex_home.to_path_buf(),
            managed: managed_otel.is_some_and(|otel| otel.headers_helper.is_some()),
            apply_to_logs: helper_targets.is_none_or(|targets| targets.logs),
            apply_to_traces: helper_targets.is_none_or(|targets| targets.traces),
            apply_to_metrics: helper_targets.is_none_or(|targets| targets.metrics),
            refresh_interval: Duration::from_millis(
                config
                    .headers_helper_refresh_interval_ms
                    .map_or(DEFAULT_HEADERS_HELPER_REFRESH_INTERVAL_MS, NonZeroU64::get),
            ),
        });
    OtelProvider::try_new_for_process(&OtelSettings {
        headers_helper,
        http_client_factory: settings.http_client_factory,
        service_name: settings.service_name.to_string(),
        service_version: settings.service_version.to_string(),
        environment: config.environment.to_string(),
        exporter,
        trace_exporter,
        metrics_exporter,
        runtime_metrics: settings.runtime_metrics,
        span_attributes: config.span_attributes.clone(),
        tracestate: config.tracestate.clone(),
    })
}
