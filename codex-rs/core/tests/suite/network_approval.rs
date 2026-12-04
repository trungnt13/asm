use anyhow::Context;
use anyhow::Result;
use codex_config::types::ApprovalsReviewer;
use codex_core::EnvironmentConfig;
use codex_core::TurnInputRequest;
use codex_core::config::Constrained;
use codex_core::windows_sandbox::WindowsSandboxLevelExt;
use codex_exec_server::REMOTE_ENVIRONMENT_ID;
use codex_features::Feature;
use codex_network_proxy::NetworkProxyConfig;
use codex_network_proxy::PROXY_ACTIVE_ENV_KEY;
use codex_network_proxy::environment_policy_from_config;
use codex_protocol::approvals::ExecApprovalKind;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::Settings;
use codex_protocol::config_types::WindowsSandboxLevel;
use codex_protocol::models::PermissionProfile;
use codex_protocol::models::PermissionProfileSnapshot;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EnvironmentConfigState;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ReviewDecision;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::protocol::TurnEnvironmentSelection;
use codex_protocol::protocol::TurnEnvironmentSelections;
use codex_protocol::user_input::UserInput;
use core_test_support::PathExt;
use core_test_support::responses::ResponseMock;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::skip_if_host_windows;
use core_test_support::skip_if_no_network;
use core_test_support::skip_if_no_remote_env;
use core_test_support::skip_if_sandbox;
use core_test_support::skip_if_target_windows;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::local;
use core_test_support::test_codex::test_codex;
use core_test_support::test_codex::turn_permission_fields;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use test_case::test_case;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_network_policy_requires_manual_escalation_to_leave_offline_sandbox() -> Result<()> {
    skip_if_target_windows!(Ok(()), "uses the POSIX/Python network fixture");
    skip_if_host_windows!(Ok(()));
    skip_if_no_network!(Ok(()));
    skip_if_sandbox!(Ok(()));
    skip_if_no_remote_env!(Ok(()));

    let server = start_mock_server().await;
    let mut builder = test_codex().with_config(|config| {
        config
            .features
            .disable(Feature::NetworkProxy)
            .expect("test config should allow feature update");
        config
            .features
            .enable(Feature::UnifiedExec)
            .expect("test config should allow feature update");
        config.permissions.network = None;
        config.permissions.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
        config
            .permissions
            .set_permission_profile(PermissionProfile::workspace_write_with(
                &[],
                NetworkSandboxPolicy::Enabled,
                /*exclude_tmpdir_env_var*/ false,
                /*exclude_slash_tmp*/ false,
            ))
            .expect("set permission profile");
    });
    let test = builder.build_with_remote_and_local_env(&server).await?;
    assert!(test.session_configured.network_proxy.is_none());

    let mut remote = test.executor_environment().selection().clone();
    const SECRET: &str = "owner-escalation-secret";
    test.fs()
        .write_file(
            &remote.cwd.join("secret.env")?,
            SECRET.as_bytes().to_vec(),
            Default::default(),
            /*sandbox*/ None,
        )
        .await?;
    let mut proxy_config = NetworkProxyConfig::default();
    proxy_config.set_allowed_domains(vec!["owner-only.invalid".to_string()]);
    for (marker, escalated, command, expected) in [
        (
            "OWNER_OFFLINE",
            false,
            r#"python3 - <<'PYTHON'
import errno, socket
try:
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.connect(('198.51.100.1', 9))
except OSError as error:
    assert error.errno in (errno.ENETUNREACH, errno.EACCES, errno.EPERM), error
    print('OWNER_OFFLINE')
else:
    raise AssertionError('direct network unexpectedly allowed')
PYTHON"#
                .to_string(),
            "OWNER_OFFLINE",
        ),
        (
            "OWNER_ESCALATION_DENIED",
            true,
            "printf should-not-run".to_string(),
            "test escalation denied",
        ),
        (
            "OWNER_ESCALATED",
            true,
            format!(
                "python3 -c \"import os,socket; assert '{PROXY_ACTIVE_ENV_KEY}' not in os.environ; sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); sock.connect(('198.51.100.1', 9)); print('OWNER_ESCALATED:unproxied')\""
            ),
            "OWNER_ESCALATED:unproxied",
        ),
        (
            "OWNER_ESCALATED_DENY_READ",
            true,
            r#"python3 - <<'PYTHON'
try:
    with open('secret.env') as secret:
        print(secret.read())
except PermissionError:
    print('READ_BLOCKED')
PYTHON"#
                .to_string(),
            "READ_BLOCKED",
        ),
    ] {
        let mut permissions = if escalated {
            test.config.permissions.permission_profile().clone()
        } else {
            PermissionProfile::workspace_write()
        };
        if marker == "OWNER_ESCALATED_DENY_READ" {
            let mut filesystem = permissions.file_system_sandbox_policy();
            filesystem.entries.push(FileSystemSandboxEntry::new(
                FileSystemPath::GlobPattern {
                    pattern: "**/secret.env".into(),
                },
                FileSystemAccessMode::Deny,
            ));
            permissions = PermissionProfile::from_runtime_permissions(
                &filesystem,
                NetworkSandboxPolicy::Restricted,
            );
        }
        let owner_config = EnvironmentConfig {
            environment_hooks: Default::default(),
            allow_login_shell: test.config.permissions.allow_login_shell,
            workspace_roots: remote.workspace_roots.clone(),
            permission_profile: PermissionProfileSnapshot::legacy(permissions),
            shell_environment_policy: test.config.permissions.shell_environment_policy.clone(),
            windows_sandbox_level: WindowsSandboxLevel::from_config(&test.config),
            windows_sandbox_type: test.config.permissions.windows_sandbox_type,
            use_legacy_landlock: test.config.features.use_legacy_landlock(),
            exec_policy: None,
            plugins: Default::default(),
            mcp_policy: None,
            network_policy: Some(environment_policy_from_config(
                &proxy_config,
                /*managed_allowed_domains_only*/ true,
            )),
            selected_capability_roots: Vec::new(),
        };
        let mut primary = local(test.cwd.path().abs());
        primary.config = EnvironmentConfigState::Ready(EnvironmentConfig {
            workspace_roots: primary.workspace_roots.clone(),
            permission_profile: PermissionProfileSnapshot::legacy(PermissionProfile::Disabled),
            network_policy: None,
            ..owner_config.clone()
        });
        remote.config = EnvironmentConfigState::Ready(owner_config);

        let mut args = network_exec_args(&command);
        args.as_object_mut().unwrap().remove("shell");
        args["environment_id"] = json!(REMOTE_ENVIRONMENT_ID);
        if escalated {
            args["sandbox_permissions"] = json!("require_escalated");
            args["justification"] = json!("exercise approved full sandbox escalation");
        }
        let responses = mount_exec_network_turn(&server, marker, marker, args).await?;
        submit_network_policy_turn(
            &test,
            "exercise the selected environment's network policy",
            vec![primary, remote.clone()],
            if escalated {
                AskForApproval::OnRequest
            } else {
                AskForApproval::Never
            },
        )
        .await?;
        if escalated {
            let event = wait_for_event(&test.codex, |event| {
                matches!(
                    event,
                    EventMsg::ExecApprovalRequest(_) | EventMsg::TurnComplete(_)
                )
            })
            .await;
            let EventMsg::ExecApprovalRequest(approval) = event else {
                anyhow::bail!("expected command approval before completion")
            };
            test.codex
                .submit(Op::ExecApproval {
                    id: approval.effective_approval_id(),
                    turn_id: Some(approval.turn_id),
                    decision: if marker == "OWNER_ESCALATION_DENIED" {
                        ReviewDecision::denied(expected)
                    } else {
                        ReviewDecision::Approved
                    },
                })
                .await?;
        }
        wait_for_completion_without_network_prompt(&test).await;
        let output = responses
            .function_call_output_text(marker)
            .context("expected remote network output")?;
        assert!(
            output.contains(expected),
            "unexpected network output for {marker}: {output}"
        );
        if marker == "OWNER_ESCALATION_DENIED" {
            assert!(!output.contains("should-not-run"));
        } else if marker == "OWNER_ESCALATED_DENY_READ" {
            assert!(!output.contains(SECRET), "{output}");
        }
    }

    Ok(())
}

#[test_case(FileSystemSandboxPolicy::read_only(); "restricted_filesystem")]
#[test_case(FileSystemSandboxPolicy::unrestricted(); "unrestricted_filesystem")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn escalated_owner_network_terminal_requires_stdin_approval(
    filesystem: FileSystemSandboxPolicy,
) -> Result<()> {
    skip_if_target_windows!(Ok(()), "uses the POSIX/Python interactive fixture");
    skip_if_host_windows!(Ok(()));
    skip_if_no_network!(Ok(()));
    skip_if_sandbox!(Ok(()));
    skip_if_no_remote_env!(Ok(()));

    let server = start_mock_server().await;
    let profile =
        PermissionProfile::from_runtime_permissions(&filesystem, NetworkSandboxPolicy::Enabled);
    let test = test_codex()
        .with_config(move |config| {
            for feature in [Feature::UnifiedExec, Feature::WriteStdinApproval] {
                config
                    .features
                    .enable(feature)
                    .expect("enable test feature");
            }
            config.permissions.network = None;
            config
                .permissions
                .set_permission_profile(profile)
                .expect("set permission profile");
        })
        .build_with_auto_env(&server)
        .await?;
    assert!(test.session_configured.network_proxy.is_none());
    let mut remote = test.executor_environment().selection().clone();
    let mut proxy = NetworkProxyConfig::default();
    proxy.set_allowed_domains(vec!["owner-only.invalid".to_string()]);
    remote.config = EnvironmentConfigState::Ready(EnvironmentConfig {
        environment_hooks: Default::default(),
        allow_login_shell: test.config.permissions.allow_login_shell,
        workspace_roots: remote.workspace_roots.clone(),
        permission_profile: PermissionProfileSnapshot::legacy(
            test.config.permissions.permission_profile().clone(),
        ),
        shell_environment_policy: test.config.permissions.shell_environment_policy.clone(),
        windows_sandbox_level: WindowsSandboxLevel::from_config(&test.config),
        windows_sandbox_type: test.config.permissions.windows_sandbox_type,
        use_legacy_landlock: test.config.features.use_legacy_landlock(),
        exec_policy: None,
        plugins: Default::default(),
        mcp_policy: None,
        network_policy: Some(environment_policy_from_config(
            &proxy, /*managed_allowed_domains_only*/ true,
        )),
        selected_capability_roots: Vec::new(),
    });

    let command = format!(
        "python3 -c \"import os; assert '{PROXY_ACTIVE_ENV_KEY}' not in os.environ; print('INPUT:' + input())\""
    );
    let mut args = network_exec_args(&command);
    args["environment_id"] = json!(REMOTE_ENVIRONMENT_ID);
    args["tty"] = json!(true);
    args["sandbox_permissions"] = json!("require_escalated");
    args["justification"] = json!("exercise approved interactive escalation");
    let launch_call = "owner-terminal-launch";
    let stdin_call = "owner-terminal-stdin";
    let responses = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_function_call(launch_call, "exec_command", &args.to_string()),
                ev_completed("owner-terminal-started"),
            ]),
            sse(vec![
                ev_function_call(
                    stdin_call,
                    "write_stdin",
                    &json!({"session_id": 1000, "chars": "hello\n", "yield_time_ms": 1_000})
                        .to_string(),
                ),
                ev_completed("owner-terminal-input"),
            ]),
            sse(vec![
                ev_assistant_message("owner-terminal-done", "done"),
                ev_completed("owner-terminal-done"),
            ]),
        ],
    )
    .await;
    submit_network_policy_turn(
        &test,
        "launch a terminal and send input",
        vec![remote],
        AskForApproval::UnlessTrusted,
    )
    .await?;
    let mut approvals = Vec::new();
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::ExecApprovalRequest(approval) => {
                test.codex
                    .submit(Op::ExecApproval {
                        id: approval.effective_approval_id(),
                        turn_id: Some(approval.turn_id),
                        decision: ReviewDecision::Approved,
                    })
                    .await?;
                approvals.push((approval.kind, approval.call_id, approval.approval_id));
            }
            EventMsg::TurnComplete(_) => break,
            _ => {}
        }
    }
    assert_eq!(
        approvals,
        vec![
            (ExecApprovalKind::Command, launch_call.to_string(), None),
            (
                ExecApprovalKind::WriteStdin,
                launch_call.to_string(),
                Some(stdin_call.to_string()),
            ),
        ]
    );
    let output = responses
        .function_call_output_text(stdin_call)
        .context("expected terminal input output")?;
    assert!(output.contains("INPUT:hello"), "{output}");
    Ok(())
}

async fn mount_exec_network_turn(
    server: &wiremock::MockServer,
    response_prefix: &str,
    call_id: &str,
    args: Value,
) -> Result<ResponseMock> {
    let responses = vec![
        sse(vec![
            ev_response_created(&format!("{response_prefix}-1")),
            ev_function_call(call_id, "exec_command", &serde_json::to_string(&args)?),
            ev_completed(&format!("{response_prefix}-1")),
        ]),
        sse(vec![
            ev_response_created(&format!("{response_prefix}-2")),
            ev_assistant_message(&format!("{response_prefix}-msg"), "done"),
            ev_completed(&format!("{response_prefix}-2")),
        ]),
    ];
    Ok(mount_sse_sequence(server, responses).await)
}

fn network_exec_args(command: &str) -> Value {
    json!({
        "shell": "/bin/sh",
        "cmd": command,
        "login": false,
        "yield_time_ms": 1_000,
    })
}

async fn submit_network_policy_turn(
    test: &TestCodex,
    prompt: &str,
    environments: Vec<TurnEnvironmentSelection>,
    approval_policy: AskForApproval,
) -> Result<()> {
    let permission_profile = PermissionProfile::workspace_write_with(
        &[],
        NetworkSandboxPolicy::Enabled,
        /*exclude_tmpdir_env_var*/ false,
        /*exclude_slash_tmp*/ false,
    );
    let (sandbox_policy, permission_profile) =
        turn_permission_fields(permission_profile, test.config.cwd.as_path());
    let turn_environment_selections =
        TurnEnvironmentSelections::new(test.config.cwd.clone(), environments);

    let input = TurnInputRequest::user_input(vec![UserInput::Text {
        text: prompt.into(),
        text_elements: Vec::new(),
    }])
    .with_thread_settings(ThreadSettingsOverrides {
        environments: Some(turn_environment_selections.into_requests()),
        approval_policy: Some(approval_policy),
        approvals_reviewer: Some(ApprovalsReviewer::User),
        sandbox_policy: Some(sandbox_policy),
        permission_profile,
        collaboration_mode: Some(CollaborationMode {
            mode: ModeKind::Default,
            settings: Settings {
                model: test.session_configured.model.clone(),
                reasoning_effort: None,
                developer_instructions: None,
            },
        }),
        ..Default::default()
    });
    test.codex.start_or_steer_turn(input).await?;
    Ok(())
}

async fn wait_for_completion_without_network_prompt(test: &TestCodex) {
    let event = wait_for_event(&test.codex, |event| {
        matches!(
            event,
            EventMsg::ExecApprovalRequest(_) | EventMsg::TurnComplete(_)
        )
    })
    .await;
    match event {
        EventMsg::TurnComplete(_) => {}
        EventMsg::ExecApprovalRequest(approval) => {
            panic!(
                "unexpected network approval request: {:?}",
                approval.command
            )
        }
        other => panic!("unexpected event: {other:?}"),
    }
}
