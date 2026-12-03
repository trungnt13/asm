use codex_protocol::shell_environment::OPENAI_FEDERATION_RULE_ID_ENV_VAR;
use codex_protocol::shell_environment::OPENAI_IDENTITY_TOKEN_FILE_ENV_VAR;
use codex_protocol::shell_environment::OPENAI_IDENTITY_TOKEN_SOURCE_ENV_VAR;
use codex_protocol::shell_environment::OPENAI_SPIFFE_AUDIENCE_ENV_VAR;
use codex_protocol::shell_environment::OPENAI_SPIFFE_ID_ENV_VAR;

#[derive(Debug, thiserror::Error)]
#[error("Workload identity authentication is unsupported in ASM")]
pub(super) struct WorkloadIdentitySessionError;

/// Detects explicit workload identity selection so it cannot fall back to another credential.
pub fn is_workload_identity_selected() -> bool {
    [
        OPENAI_FEDERATION_RULE_ID_ENV_VAR,
        OPENAI_IDENTITY_TOKEN_FILE_ENV_VAR,
        OPENAI_IDENTITY_TOKEN_SOURCE_ENV_VAR,
        OPENAI_SPIFFE_AUDIENCE_ENV_VAR,
        OPENAI_SPIFFE_ID_ENV_VAR,
    ]
    .into_iter()
    .any(|name| std::env::var_os(name).is_some())
}
