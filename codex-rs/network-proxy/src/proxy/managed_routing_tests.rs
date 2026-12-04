use super::ManagedProxyRouting;
use super::NetworkProxy;
use crate::config::NetworkProxyConfig;
use crate::state::network_proxy_state_for_policy;
use pretty_assertions::assert_eq;
use std::io;
use std::sync::Arc;

#[tokio::test]
async fn dedicated_listeners_are_not_supported() -> anyhow::Result<()> {
    let proxy = NetworkProxy::builder()
        .state(Arc::new(network_proxy_state_for_policy(
            NetworkProxyConfig {
                enabled: true,
                ..NetworkProxyConfig::default()
            },
        )))
        .managed_proxy_routing(ManagedProxyRouting::DedicatedListeners)
        .build()
        .await?;

    let error = proxy.run().await.err().expect("proxy startup must fail");
    let error = error.downcast::<io::Error>()?;
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert_eq!(
        error.to_string(),
        "managed network proxy runtime is not supported in SEN"
    );
    Ok(())
}
