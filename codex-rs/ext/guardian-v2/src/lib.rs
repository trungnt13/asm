//! Keeps the Guardian V2 registration API without installing a reviewer.

use std::sync::Arc;
use std::sync::Weak;

use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_login::AuthManager;

pub fn install(
    _registry: &mut ExtensionRegistryBuilder<Config>,
    _auth_manager: Arc<AuthManager>,
    _thread_manager: Weak<ThreadManager>,
) {
}

pub fn install_reviewer(
    _registry: &mut ExtensionRegistryBuilder<Config>,
    _thread_manager: Weak<ThreadManager>,
) {
}
