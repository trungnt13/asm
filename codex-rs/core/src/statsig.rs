//! Keeps Statsig disabled for ASM launch paths.

use std::sync::Arc;

use codex_login::AuthManager;
pub use codex_statsig::DynamicConfig;
pub use codex_statsig::Gate;
pub use codex_statsig::StatsigRuntime;

use crate::config::Config;

/// Identifies the launch surface that requested the flag store.
pub enum StatsigSurface {
    Cli,
    Exec,
    AppServer,
    Tui,
    Sandbox,
    ExecServer,
    RemoteExecutor,
}

/// The credential source selected by the launch path.
pub enum HostIdentity {
    ServingAccount { auth: Arc<AuthManager> },
    LocalAccount,
    Installation,
}

impl Config {
    pub fn statsig_enabled(&self) -> bool {
        false
    }

    pub async fn start_statsig(
        &self,
        _surface: StatsigSurface,
        _identity: HostIdentity,
    ) -> Option<Arc<StatsigRuntime>> {
        None
    }
}
