//! Keeps legacy board deletion without installing Guardian V3.

use std::sync::Arc;
use std::sync::Weak;

use codex_core::CodexThread;
use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_core::guardian_review::ReviewPreparationError;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_message_board::LocalBoard;
use codex_message_board::LocalBoardOptions;
use codex_message_board::MessageBoardHost;
use codex_protocol::SessionId;
use codex_protocol::ThreadId;
use codex_state::SqliteConfig;

pub fn install(
    _registry: &mut ExtensionRegistryBuilder<Config>,
    _manager: Weak<ThreadManager>,
    _config: &Config,
    _board_host: impl Fn(ThreadId) -> Arc<dyn MessageBoardHost> + Send + Sync + 'static,
) {
}

pub fn install_shadow(
    _registry: &mut ExtensionRegistryBuilder<Config>,
    _manager: Weak<ThreadManager>,
    _board_host: impl Fn(ThreadId) -> Arc<dyn MessageBoardHost> + Send + Sync + 'static,
) {
}

pub async fn route_pending_history(_root: Arc<CodexThread>) -> Result<(), ReviewPreparationError> {
    Err(ReviewPreparationError::ReviewerUnavailable)
}

const GUARDIAN_BOARD_NAMESPACE: &str = "guardian";

/// Storage selected by the Guardian consumer for setup, opening and cleanup.
pub fn local_board_options() -> LocalBoardOptions {
    LocalBoardOptions {
        storage_namespace: GUARDIAN_BOARD_NAMESPACE.into(),
    }
}

/// Selects the owning main thread's board. The housekeeper uses a read-write connection
/// and reviewers use read-only connections. Cleanup uses the same namespace and root identity.
pub fn local_board(sqlite: SqliteConfig, root: SessionId) -> LocalBoard {
    LocalBoard::new(sqlite, root).with_options(local_board_options())
}

/// Permanently deletes evidence boards owned by these main threads.
/// Hosts invoke this only when Guardian V3 is enabled.
pub async fn delete_local_boards(
    sqlite: &SqliteConfig,
    roots: &[SessionId],
) -> codex_protocol::error::Result<()> {
    codex_message_board::LocalAgentMessageBoard::delete_boards(
        sqlite,
        &local_board_options(),
        roots,
    )
    .await
}
