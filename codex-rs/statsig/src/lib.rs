//! Local defaults for Statsig consumers in ASM.

mod evaluations;

pub use codex_backend_client::StatsigBootstrapContext;
use codex_http_client::RouteAwareClientPool;
pub use evaluations::DynamicConfig;
pub use evaluations::Gate;
pub use evaluations::StatsigIdentity;
pub use evaluations::StatsigRuntime;

#[derive(Debug)]
pub struct StatsigHttpClient;

impl StatsigHttpClient {
    pub fn new(_client: RouteAwareClientPool) -> Self {
        Self
    }
}
