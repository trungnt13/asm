use super::ExporterScope;
use crate::config::OtelExporter;
use crate::config::OtelHttpProtocol;
use crate::config::OtelSettings;
use crate::config::SERVICE_VERSION_ATTRIBUTE;
use crate::headers_helper::HeadersHelper;
use gethostname::gethostname;
use opentelemetry::Context;
use opentelemetry::KeyValue;
use opentelemetry::trace::Span as _;
use opentelemetry_otlp::LogExporter;
use opentelemetry_otlp::OTEL_EXPORTER_OTLP_LOGS_TIMEOUT;
use opentelemetry_otlp::OTEL_EXPORTER_OTLP_TRACES_TIMEOUT;
use opentelemetry_otlp::Protocol;
use opentelemetry_otlp::SpanExporter;
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_otlp::WithHttpConfig;
use opentelemetry_otlp::WithTonicConfig;
use opentelemetry_otlp::tonic_types::metadata::MetadataMap;
use opentelemetry_otlp::tonic_types::transport::ClientTlsConfig;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::logs::SdkLoggerProvider;
use opentelemetry_sdk::runtime;
use opentelemetry_sdk::trace::BatchSpanProcessor;
use opentelemetry_sdk::trace::SdkTracerProvider;
use opentelemetry_sdk::trace::Span;
use opentelemetry_sdk::trace::SpanData;
use opentelemetry_sdk::trace::SpanProcessor;
use opentelemetry_sdk::trace::TracerProviderBuilder;
use opentelemetry_sdk::trace::span_processor_with_async_runtime::BatchSpanProcessor as TokioBatchSpanProcessor;
use std::collections::HashMap;
use std::error::Error;
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tracing::debug;

const ENV_ATTRIBUTE: &str = "env";
const HOST_NAME_ATTRIBUTE: &str = "host.name";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ResourceKind {
    Logs,
    Traces,
}

#[derive(Default)]
pub(super) struct CollectorHeaders {
    pub(super) logs: Option<Arc<HeadersHelper>>,
    pub(super) traces: Option<Arc<HeadersHelper>>,
    pub(super) metrics: Option<Arc<HeadersHelper>>,
    pub(super) helper: Option<Arc<HeadersHelper>>,
}

impl CollectorHeaders {
    pub(super) fn start<E: ExporterScope>(settings: &OtelSettings) -> io::Result<Self> {
        let Some(config) = settings
            .headers_helper
            .as_ref()
            .filter(|_| E::CONFIGURE_HTTP_CLIENT)
        else {
            return Ok(Self::default());
        };

        let for_logs =
            config.apply_to_logs && matches!(settings.exporter, OtelExporter::OtlpHttp { .. });
        let for_traces = config.apply_to_traces
            && matches!(settings.trace_exporter, OtelExporter::OtlpHttp { .. });
        let for_metrics = config.apply_to_metrics
            && matches!(settings.metrics_exporter, OtelExporter::OtlpHttp { .. });
        let helper = (for_logs || for_traces || for_metrics)
            .then(|| {
                HeadersHelper::start(
                    config,
                    settings.http_client_factory.network_policy().clone(),
                )
            })
            .transpose()?;
        Ok(Self {
            logs: helper.clone().filter(|_| for_logs),
            traces: helper.clone().filter(|_| for_traces),
            metrics: helper.clone().filter(|_| for_metrics),
            helper,
        })
    }
}

pub(super) fn make_resource(settings: &OtelSettings, kind: ResourceKind) -> Resource {
    Resource::builder()
        .with_service_name(settings.service_name.clone())
        .with_attributes(resource_attributes(
            settings,
            detected_host_name().as_deref(),
            kind,
        ))
        .build()
}

fn resource_attributes(
    settings: &OtelSettings,
    host_name: Option<&str>,
    kind: ResourceKind,
) -> Vec<KeyValue> {
    let mut attributes = vec![
        KeyValue::new(SERVICE_VERSION_ATTRIBUTE, settings.service_version.clone()),
        KeyValue::new(ENV_ATTRIBUTE, settings.environment.clone()),
    ];
    if kind == ResourceKind::Logs
        && let Some(host_name) = host_name.and_then(normalize_host_name)
    {
        attributes.push(KeyValue::new(HOST_NAME_ATTRIBUTE, host_name));
    }
    attributes
}

fn detected_host_name() -> Option<String> {
    let host_name = gethostname();
    normalize_host_name(host_name.to_string_lossy().as_ref())
}

fn normalize_host_name(host_name: &str) -> Option<String> {
    let host_name = host_name.trim();
    (!host_name.is_empty()).then(|| host_name.to_owned())
}

fn tracer_provider_builder(
    resource: &Resource,
    span_attributes: HashMap<String, String>,
) -> TracerProviderBuilder {
    let builder = SdkTracerProvider::builder().with_resource(resource.clone());
    if span_attributes.is_empty() {
        builder
    } else {
        builder.with_span_processor(SpanAttributesProcessor {
            attributes: span_attributes,
        })
    }
}

/// Applies configured attributes when spans start.
///
/// Resource attributes describe the provider process. These attributes are
/// per-span metadata, so they need to be attached before each span is exported.
#[derive(Debug)]
struct SpanAttributesProcessor {
    attributes: HashMap<String, String>,
}

impl SpanProcessor for SpanAttributesProcessor {
    fn on_start(&self, span: &mut Span, _cx: &Context) {
        for (key, value) in self.attributes.iter() {
            span.set_attribute(KeyValue::new(key.clone(), value.clone()));
        }
    }

    fn on_end(&self, _span: SpanData) {}

    fn force_flush(&self) -> OTelSdkResult {
        Ok(())
    }

    fn shutdown_with_timeout(&self, _timeout: Duration) -> OTelSdkResult {
        Ok(())
    }
}

pub(super) fn build_logger(
    resource: &Resource,
    exporter: &OtelExporter,
    factory: &codex_http_client::HttpClientFactory,
    headers_helper: Option<Arc<HeadersHelper>>,
) -> Result<SdkLoggerProvider, Box<dyn Error>> {
    let headers_helper =
        headers_helper.filter(|_| matches!(exporter, OtelExporter::OtlpHttp { .. }));
    let mut builder = SdkLoggerProvider::builder().with_resource(resource.clone());

    match crate::config::resolve_exporter(exporter) {
        OtelExporter::None => return Ok(builder.build()),
        OtelExporter::Statsig => unreachable!("statsig exporter should be resolved"),
        OtelExporter::OtlpGrpc {
            endpoint,
            headers,
            tls,
        } => {
            debug!("Using OTLP Grpc exporter: {endpoint}");

            let header_map = crate::otlp::build_header_map(&headers);

            let base_tls_config = ClientTlsConfig::new()
                .with_enabled_roots()
                .assume_http2(true);

            let tls_config = match tls.as_ref() {
                Some(tls) => crate::otlp::build_grpc_tls_config(&endpoint, base_tls_config, tls)?,
                None => base_tls_config,
            };

            let exporter = LogExporter::builder()
                .with_tonic()
                .with_endpoint(endpoint)
                .with_metadata(MetadataMap::from_headers(header_map))
                .with_tls_config(tls_config)
                .build()?;

            builder = builder.with_batch_exporter(crate::network_policy::PolicyExporter {
                exporter,
                policy: factory.network_policy().clone(),
            });
        }
        OtelExporter::OtlpHttp {
            endpoint,
            headers,
            protocol,
            tls,
        } => {
            debug!("Using OTLP Http exporter: {endpoint}");

            let protocol = match protocol {
                OtelHttpProtocol::Binary => Protocol::HttpBinary,
                OtelHttpProtocol::Json => Protocol::HttpJson,
            };

            let mut exporter_builder = LogExporter::builder()
                .with_http()
                .with_endpoint(endpoint)
                .with_protocol(protocol)
                .with_headers(headers);

            if headers_helper.is_some() || factory.network_policy().is_managed() {
                let client = crate::otlp::build_async_http_client(
                    factory,
                    tls.as_ref(),
                    OTEL_EXPORTER_OTLP_LOGS_TIMEOUT,
                    headers_helper,
                )?;
                exporter_builder = exporter_builder.with_http_client(client);
            } else if let Some(tls) = tls.as_ref() {
                let client = crate::otlp::build_http_client(tls, OTEL_EXPORTER_OTLP_LOGS_TIMEOUT)?;
                exporter_builder = exporter_builder.with_http_client(client);
            }

            let exporter = exporter_builder.build()?;

            builder = builder.with_batch_exporter(crate::network_policy::PolicyExporter {
                exporter,
                policy: factory.network_policy().clone(),
            });
        }
    }

    Ok(builder.build())
}

pub(super) fn build_tracer_provider<E: ExporterScope>(
    resource: &Resource,
    exporter: &OtelExporter,
    span_attributes: HashMap<String, String>,
    factory: &codex_http_client::HttpClientFactory,
    headers_helper: Option<Arc<HeadersHelper>>,
) -> Result<SdkTracerProvider, Box<dyn Error>> {
    let headers_helper =
        headers_helper.filter(|_| matches!(exporter, OtelExporter::OtlpHttp { .. }));
    let span_exporter = match crate::config::resolve_exporter(exporter) {
        OtelExporter::None => return Ok(tracer_provider_builder(resource, span_attributes).build()),
        OtelExporter::Statsig => unreachable!("statsig exporter should be resolved"),
        OtelExporter::OtlpGrpc { .. } if !E::ALL => {
            return Err("this provider requires OTLP/HTTP for traces".into());
        }
        OtelExporter::OtlpGrpc {
            endpoint,
            headers,
            tls,
        } => {
            debug!("Using OTLP Grpc exporter for traces: {endpoint}");

            let header_map = crate::otlp::build_header_map(&headers);

            let base_tls_config = ClientTlsConfig::new()
                .with_enabled_roots()
                .assume_http2(true);

            let tls_config = match tls.as_ref() {
                Some(tls) => crate::otlp::build_grpc_tls_config(&endpoint, base_tls_config, tls)?,
                None => base_tls_config,
            };

            SpanExporter::builder()
                .with_tonic()
                .with_endpoint(endpoint)
                .with_metadata(MetadataMap::from_headers(header_map))
                .with_tls_config(tls_config)
                .build()?
        }
        OtelExporter::OtlpHttp {
            endpoint,
            headers,
            protocol,
            tls,
        } => {
            debug!("Using OTLP Http exporter for traces: {endpoint}");

            let protocol = match protocol {
                OtelHttpProtocol::Binary => Protocol::HttpBinary,
                OtelHttpProtocol::Json => Protocol::HttpJson,
            };

            let mut exporter_builder = SpanExporter::builder()
                .with_http()
                .with_endpoint(endpoint)
                .with_protocol(protocol)
                .with_headers(headers);

            if E::CONFIGURE_HTTP_CLIENT {
                let use_tokio_processor = crate::otlp::current_tokio_runtime_is_multi_thread();
                if use_tokio_processor
                    || headers_helper.is_some()
                    || factory.network_policy().is_managed()
                {
                    let client = crate::otlp::build_async_http_client(
                        factory,
                        tls.as_ref(),
                        OTEL_EXPORTER_OTLP_TRACES_TIMEOUT,
                        headers_helper,
                    )?;
                    exporter_builder = exporter_builder.with_http_client(client);
                } else if let Some(tls) = tls.as_ref() {
                    let client =
                        crate::otlp::build_http_client(tls, OTEL_EXPORTER_OTLP_TRACES_TIMEOUT)?;
                    exporter_builder = exporter_builder.with_http_client(client);
                }

                if use_tokio_processor {
                    let processor = TokioBatchSpanProcessor::builder(
                        crate::network_policy::PolicyExporter {
                            exporter: exporter_builder.build()?,
                            policy: factory.network_policy().clone(),
                        },
                        runtime::Tokio,
                    )
                    .build();

                    return Ok(tracer_provider_builder(resource, span_attributes)
                        .with_span_processor(processor)
                        .build());
                }
            }

            exporter_builder.build()?
        }
    };

    let processor = BatchSpanProcessor::builder(crate::network_policy::PolicyExporter {
        exporter: span_exporter,
        policy: factory.network_policy().clone(),
    })
    .build();

    Ok(tracer_provider_builder(resource, span_attributes)
        .with_span_processor(processor)
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::tests::test_otel_settings;
    use pretty_assertions::assert_eq;

    #[test]
    fn resource_attributes_include_host_name_when_present() {
        let attrs = resource_attributes(
            &test_otel_settings(),
            Some("opentelemetry-test"),
            ResourceKind::Logs,
        );

        let host_name = attrs
            .iter()
            .find(|kv| kv.key.as_str() == HOST_NAME_ATTRIBUTE)
            .map(|kv| kv.value.as_str().to_string());

        assert_eq!(host_name, Some("opentelemetry-test".to_string()));
    }

    #[test]
    fn resource_attributes_omit_host_name_when_missing_or_empty() {
        let missing = resource_attributes(
            &test_otel_settings(),
            /*host_name*/ None,
            ResourceKind::Logs,
        );
        let empty = resource_attributes(&test_otel_settings(), Some("   "), ResourceKind::Logs);
        let trace_attrs = resource_attributes(
            &test_otel_settings(),
            Some("opentelemetry-test"),
            ResourceKind::Traces,
        );

        assert!(
            !missing
                .iter()
                .any(|kv| kv.key.as_str() == HOST_NAME_ATTRIBUTE)
        );
        assert!(
            !empty
                .iter()
                .any(|kv| kv.key.as_str() == HOST_NAME_ATTRIBUTE)
        );
        assert!(
            !trace_attrs
                .iter()
                .any(|kv| kv.key.as_str() == HOST_NAME_ATTRIBUTE)
        );
    }
}
