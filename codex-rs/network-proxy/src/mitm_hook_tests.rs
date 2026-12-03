use super::*;
use crate::NetworkMode;

#[test]
fn rejects_secret_user_agent_before_loading_the_source() {
    for placeholder in [None, Some("guest".to_string())] {
        let header = InjectedHeaderConfig {
            name: "User-Agent".to_string(),
            secret_env_var: Some("PROXY_SECRET".to_string()),
            placeholder,
            ..Default::default()
        };
        assert!(validate_injected_headers(&[header]).is_err());
    }
}

fn base_config() -> NetworkProxyConfig {
    NetworkProxyConfig {
        mitm: true,
        mode: NetworkMode::Limited,
        ..NetworkProxyConfig::default()
    }
}

fn github_hook() -> MitmHookConfig {
    MitmHookConfig {
        host: "api.github.com".to_string(),
        matcher: MitmHookMatchConfig {
            methods: vec!["POST".to_string(), "PUT".to_string()],
            path_prefixes: vec!["/repos/openai/".to_string()],
            ..MitmHookMatchConfig::default()
        },
        actions: MitmHookActionsConfig {
            body_secret_substitution: None,
            aws_sigv4: None,
            strip_request_headers: vec!["authorization".to_string()],
            inject_request_headers: vec![InjectedHeaderConfig {
                placeholder: None,
                name: "authorization".to_string(),
                secret_env_var: Some("CODEX_GITHUB_TOKEN".to_string()),
                secret_file: None,
                prefix: Some("Bearer ".to_string()),
            }],
        },
    }
}

#[test]
fn validate_requires_mitm_for_hooks() {
    let mut config = base_config();
    config.mitm = false;
    config.mitm_hooks = vec![github_hook()];

    let err = validate_mitm_hook_config(&config).expect_err("hooks require mitm");
    assert!(
        err.to_string()
            .contains("network.mitm_hooks requires network.mitm = true")
    );
}

#[test]
fn validate_allows_hooks_in_full_mode() {
    let mut config = base_config();
    config.mode = NetworkMode::Full;
    config.mitm_hooks = vec![github_hook()];

    validate_mitm_hook_config(&config).expect("hooks should be allowed in full mode");
}

#[test]
fn validate_rejects_body_matchers_for_now() {
    let mut config = base_config();
    let mut hook = github_hook();
    hook.matcher.body = Some(MitmHookBodyConfig(serde_json::json!({
        "repository": "openai/codex"
    })));
    config.mitm_hooks = vec![hook];

    let err = validate_mitm_hook_config(&config).expect_err("body matchers are reserved");
    assert!(err.to_string().contains("match.body is reserved"));
}

#[test]
fn validate_rejects_relative_secret_file() {
    let mut config = base_config();
    let mut hook = github_hook();
    hook.actions.inject_request_headers[0].secret_env_var = None;
    hook.actions.inject_request_headers[0].secret_file = Some("token.txt".to_string());
    config.mitm_hooks = vec![hook];

    let err = validate_mitm_hook_config(&config).expect_err("secret file must be absolute");
    assert!(format!("{err:#}").contains("secret_file must be an absolute path"));
}

#[test]
fn validate_rejects_dual_secret_sources() {
    let mut config = base_config();
    let mut hook = github_hook();
    hook.actions.inject_request_headers[0].secret_file = Some("/tmp/github-token".to_string());
    config.mitm_hooks = vec![hook];

    let err = validate_mitm_hook_config(&config).expect_err("dual secret sources invalid");
    assert!(format!("{err:#}").contains("exactly one of secret_env_var or secret_file"));
}

#[test]
fn validate_rejects_invalid_wildcard_path_pattern() {
    let mut config = base_config();
    let mut hook = github_hook();
    hook.matcher.path_prefixes = vec!["pattern:/repos/[".to_string()];
    config.mitm_hooks = vec![hook];

    let err = validate_mitm_hook_config(&config).expect_err("invalid glob should fail");
    assert!(format!("{err:#}").contains("invalid glob pattern"));
}
