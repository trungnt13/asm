use crate::config::OtelExporter;
use crate::config::OtelHttpProtocol;
use crate::headers_helper::HeadersHelper;
use crate::metrics::MetricsError;
use crate::metrics::Result;
use crate::network_policy::PolicyExporter;
use crate::provider::ExporterScope;
use opentelemetry_otlp::Compression;
use opentelemetry_otlp::MetricExporter;
use opentelemetry_otlp::OTEL_EXPORTER_OTLP_COMPRESSION;
use opentelemetry_otlp::OTEL_EXPORTER_OTLP_HEADERS;
use opentelemetry_otlp::OTEL_EXPORTER_OTLP_METRICS_COMPRESSION;
use opentelemetry_otlp::OTEL_EXPORTER_OTLP_METRICS_HEADERS;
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
        &exporter,
        std::env::var("OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE")
            .ok()
            .as_deref(),
    );
    Ok(PolicyExporter {
        exporter: build_otlp_metric_exporter::<E>(
            exporter,
            temporality,
            factory,
            headers_helper,
            /*compression*/ None,
        )?,
        policy: factory.network_policy().clone(),
    })
}

fn otlp_metrics_temporality(exporter: &OtelExporter, preference: Option<&str>) -> Temporality {
    // Select before resolving Statsig to OTLP so its built-in route stays Delta.
    match exporter {
        OtelExporter::None | OtelExporter::Statsig => Temporality::Delta,
        OtelExporter::OtlpGrpc { .. } | OtelExporter::OtlpHttp { .. } => match preference {
            Some(value) if value.eq_ignore_ascii_case("cumulative") => Temporality::Cumulative,
            Some(value) if value.eq_ignore_ascii_case("lowmemory") => Temporality::LowMemory,
            // Preserve Codex's existing default for unset, empty, or unknown values.
            _ => Temporality::Delta,
        },
    }
}

fn build_otlp_metric_exporter<E: ExporterScope>(
    exporter: OtelExporter,
    temporality: Temporality,
    factory: &codex_http_client::HttpClientFactory,
    headers_helper: Option<Arc<HeadersHelper>>,
    compression: Option<Compression>,
) -> Result<MetricExporter> {
    match exporter {
        OtelExporter::None => Err(MetricsError::ExporterDisabled),
        OtelExporter::Statsig => {
            // Leave explicit OTLP overrides to the SDK.
            let compression = [
                OTEL_EXPORTER_OTLP_METRICS_COMPRESSION,
                OTEL_EXPORTER_OTLP_COMPRESSION,
                OTEL_EXPORTER_OTLP_METRICS_HEADERS,
                OTEL_EXPORTER_OTLP_HEADERS,
            ]
            .into_iter()
            .all(|key| std::env::var_os(key).is_none())
            .then_some(Compression::Zstd);
            build_otlp_metric_exporter::<E>(
                crate::config::resolve_exporter(&OtelExporter::Statsig),
                temporality,
                factory,
                /*headers_helper*/ None,
                compression,
            )
        }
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

            let mut exporter_builder = MetricExporter::builder()
                .with_http()
                .with_endpoint(endpoint)
                .with_temporality(temporality)
                .with_protocol(protocol)
                .with_headers(headers);

            if let Some(compression) = compression {
                exporter_builder = exporter_builder.with_compression(compression);
            }

            if E::CONFIGURE_HTTP_CLIENT {
                if headers_helper.is_some() || factory.network_policy().is_managed() {
                    let client = crate::otlp::build_async_http_client(
                        factory,
                        tls.as_ref(),
                        OTEL_EXPORTER_OTLP_METRICS_TIMEOUT,
                        headers_helper,
                    )
                    .map_err(|err| MetricsError::InvalidConfig {
                        message: err.to_string(),
                    })?;
                    exporter_builder = exporter_builder.with_http_client(client);
                } else if let Some(tls) = tls.as_ref() {
                    let client =
                        crate::otlp::build_http_client(tls, OTEL_EXPORTER_OTLP_METRICS_TIMEOUT)
                            .map_err(|err| MetricsError::InvalidConfig {
                                message: err.to_string(),
                            })?;
                    exporter_builder = exporter_builder.with_http_client(client);
                }
            }

            exporter_builder
                .build()
                .map_err(|source| MetricsError::ExporterBuild { source })
        }
    }
}
