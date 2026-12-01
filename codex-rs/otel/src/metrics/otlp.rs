use crate::config::OtelExporter;
use crate::config::OtelHttpProtocol;
use crate::headers_helper::HeadersHelper;
use crate::metrics::MetricsError;
use crate::metrics::Result;
use crate::network_policy::PolicyExporter;
use crate::otlp::HttpExporterTransport;
use crate::provider::ExporterScope;
use opentelemetry_otlp::MetricExporter;
use opentelemetry_otlp::OTEL_EXPORTER_OTLP_METRICS_TIMEOUT;
use opentelemetry_otlp::Protocol;
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_otlp::WithHttpConfig;
use opentelemetry_otlp::WithTonicConfig;
use opentelemetry_otlp::tonic_types::metadata::MetadataMap;
use opentelemetry_otlp::tonic_types::transport::ClientTlsConfig;
use opentelemetry_sdk::metrics::Temporality;
use std::sync::Arc;
use tracing::debug;

pub(super) fn metric_exporter<E: ExporterScope>(
    exporter: OtelExporter,
    factory: &codex_http_client::HttpClientFactory,
    headers_helper: Option<Arc<HeadersHelper>>,
) -> Result<PolicyExporter<MetricExporter>> {
    let temporality = otlp_metrics_temporality(
        std::env::var("OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE")
            .ok()
            .as_deref(),
    );

    match exporter {
        OtelExporter::None | OtelExporter::Statsig => Err(MetricsError::ExporterDisabled),
        OtelExporter::OtlpGrpc { .. } if !E::ALL => Err(MetricsError::InvalidConfig {
            message: "this provider requires OTLP/HTTP for metrics".into(),
        }),
        OtelExporter::OtlpGrpc {
            endpoint,
            headers,
            tls,
        } => {
            debug!("Using OTLP Grpc exporter for metrics: {endpoint}");

            let header_map = crate::otlp::build_header_map(&headers);

            let base_tls_config = ClientTlsConfig::new()
                .with_enabled_roots()
                .assume_http2(true);

            let tls_config = match tls.as_ref() {
                Some(tls) => crate::otlp::build_grpc_tls_config(&endpoint, base_tls_config, tls)
                    .map_err(|err| MetricsError::InvalidConfig {
                        message: err.to_string(),
                    })?,
                None => base_tls_config,
            };

            MetricExporter::builder()
                .with_tonic()
                .with_endpoint(endpoint)
                .with_temporality(temporality)
                .with_metadata(MetadataMap::from_headers(header_map))
                .with_tls_config(tls_config)
                .build()
                .map(|exporter| PolicyExporter {
                    exporter,
                    unsupported_sdk_policy: Some(factory.network_policy().clone()),
                })
                .map_err(|source| MetricsError::ExporterBuild { source })
        }
        OtelExporter::OtlpHttp {
            endpoint,
            headers,
            protocol,
            tls,
        } => {
            debug!("Using OTLP Http exporter for metrics: {endpoint}");

            let protocol = match protocol {
                OtelHttpProtocol::Binary => Protocol::HttpBinary,
                OtelHttpProtocol::Json => Protocol::HttpJson,
            };

            let exporter_builder = MetricExporter::builder()
                .with_http()
                .with_endpoint(endpoint)
                .with_temporality(temporality)
                .with_protocol(protocol)
                .with_headers(headers);

            let (exporter_builder, unsupported_sdk_policy) = if E::CONFIGURE_HTTP_CLIENT {
                crate::otlp::configure_http_exporter(
                    exporter_builder,
                    factory,
                    tls.as_ref(),
                    OTEL_EXPORTER_OTLP_METRICS_TIMEOUT,
                    headers_helper,
                    HttpExporterTransport::PreferBlocking,
                )
                .map_err(|err| MetricsError::InvalidConfig {
                    message: err.to_string(),
                })?
            } else {
                (exporter_builder, Some(factory.network_policy().clone()))
            };

            exporter_builder
                .build()
                .map(|exporter| PolicyExporter {
                    exporter,
                    unsupported_sdk_policy,
                })
                .map_err(|source| MetricsError::ExporterBuild { source })
        }
    }
}

fn otlp_metrics_temporality(preference: Option<&str>) -> Temporality {
    match preference {
        Some(value) if value.eq_ignore_ascii_case("cumulative") => Temporality::Cumulative,
        Some(value) if value.eq_ignore_ascii_case("lowmemory") => Temporality::LowMemory,
        // Preserve Codex's existing default for unset, empty, or unknown values.
        _ => Temporality::Delta,
    }
}
