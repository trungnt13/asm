use anyhow::Result;
use anyhow::ensure;
use http::uri::Authority;
use std::str::FromStr;

/// Trusted HTTP CONNECT endpoint with an explicit port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TcpUpstreamProxy(Authority);

impl FromStr for TcpUpstreamProxy {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        let endpoint = raw.parse::<Authority>()?;
        ensure!(
            !endpoint.host().is_empty()
                && !endpoint.as_str().contains('@')
                && endpoint.port_u16().is_some_and(|port| port != 0),
            "TCP upstream proxy requires a host and an explicit, nonzero port"
        );
        Ok(Self(endpoint))
    }
}
