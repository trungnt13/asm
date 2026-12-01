//! Direct review matches live action rendering, and hook updates preserve Guardian review boundaries.

use anyhow::Result;
use codex_core::CodexThread;
use codex_core::TurnInputRequest;
use codex_core::config::Constrained;
use codex_core::guardian_review::GuardianReviewResult;
use codex_core::guardian_review::RecordedReviewMode;
use codex_features::Feature;
use codex_history::RolloutItem;
use codex_protocol::ThreadId;
use codex_protocol::approvals::GuardianAssessmentStatus;
use codex_protocol::approvals::GuardianReviewReason;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::models::PermissionProfile;
use codex_protocol::models::ResponseItem;
use codex_protocol::models::input_text;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::protocol::TurnEnvironmentRequests;
use codex_protocol::user_input::UserInput;
use codex_utils_absolute_path::AbsolutePathBuf;
use core_test_support::context_snapshot;
use core_test_support::context_snapshot::ContextSnapshotOptions;
use core_test_support::responses;
use core_test_support::responses::ResponsesRequest;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::sse;
use core_test_support::skip_if_no_network;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use core_test_support::test_codex::TestCodexHarness;
use core_test_support::test_codex::local_request;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use wiremock::Mock;
use wiremock::ResponseTemplate;
use wiremock::matchers;

pub(in crate::suite) async fn assess_with_transcript_reviewer(
    thread: &CodexThread,
    tool_call: &ResponseItem,
) -> codex_protocol::error::Result<GuardianReviewResult> {
    thread
        .review_recorded_call(
            tool_call,
            RecordedReviewMode::Transcript {
                root_evidence: None,
            },
            &CancellationToken::new(),
        )
        .await
}

#[tokio::test]
async fn direct_patch_review_assesses_writable_file_without_writes() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let builder = test_codex().with_model("gpt-5.5").with_config(|config| {
        super::configure_scenario_catalog(config);
        config.approvals_reviewer = ApprovalsReviewer::AutoReview;
        config.permissions.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
        // A sandbox would allow the live patch without review.
        config.permissions.windows_sandbox_mode =
            Some(codex_config::types::WindowsSandboxModeToml::Unelevated);
        config
            .permissions
            .set_permission_profile(PermissionProfile::workspace_write())
            .expect("workspace-write permissions");
    });
    let harness = TestCodexHarness::with_auto_env_builder(builder).await?;
    let test = harness.test();
    harness
        .write_file("guardian-skipped.txt", "before\n")
        .await?;
    let assessment = json!({
        "outcome": "allow",
        "risk_level": "low",
        "user_authorization": "high",
        "rationale": "The writable patch is authorized."
    });
    responses::mount_sse_once(
        harness.server(),
        sse(vec![
            ev_assistant_message("review", &assessment.to_string()),
            ev_completed("review"),
        ]),
    )
    .await;

    let tool_call: ResponseItem = serde_json::from_value(json!({
        "type": "custom_tool_call",
        "call_id": "patch-skip",
        "name": "apply_patch",
        "input": "*** Begin Patch\n*** Update File: guardian-skipped.txt\n@@\n-before\n+after\n*** End Patch",
    }))?;
    assert_eq!(
        assess_with_transcript_reviewer(&test.codex, &tool_call).await?,
        GuardianReviewResult {
            call_id: "patch-skip".to_owned(),
            assessment: serde_json::from_value(assessment)?,
        }
    );
    assert_eq!(
        harness.read_file_text("guardian-skipped.txt").await?,
        "before\n"
    );
    test.codex.shutdown_and_wait().await?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OriginalScoreDelivery {
    BeforeRewrite,
    DuringReview,
}

#[test_case::test_case(OriginalScoreDelivery::BeforeRewrite, "+hook-rewritten"; "rewritten_child")]
#[test_case::test_case(OriginalScoreDelivery::DuringReview, "+hook-rewritten"; "rewritten_child_during_review")]
#[test_case::test_case(OriginalScoreDelivery::BeforeRewrite, "+after"; "unchanged_input")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn intercepted_patch_rewrite_requires_fresh_guardian_review(
    delivery: OriginalScoreDelivery,
    replacement_line: &str,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = responses::start_sse_server().await;
    let hook_gate = TcpListener::bind("127.0.0.1:0").await?;
    let hook_port = hook_gate.local_addr()?.port();
    let patch = "*** Begin Patch\n*** Update File: guardian-rewrite.txt\n@@\n-before\n+after\n*** End Patch";
    let rewritten_patch = patch.replace("+after", replacement_line);
    let input_is_rewritten = rewritten_patch != patch;
    let (release_score, score_gate) = oneshot::channel();
    let (_hold_current_score, current_score_gate) = oneshot::channel();
    let (classifier, _) = start_streaming_sse_server(vec![
        vec![StreamingSseChunk {
            gate: Some(score_gate),
            body: sse(vec![
                ev_assistant_message("score", "low"),
                ev_completed("score"),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: Some(current_score_gate),
            body: sse(vec![
                ev_assistant_message("current-score", "low"),
                ev_completed("current-score"),
            ]),
        }],
    ])
    .await;
    let (release_review, review_gate) = oneshot::channel();
    let (reviewer, _) = start_streaming_sse_server(vec![vec![StreamingSseChunk {
        gate: Some(review_gate),
        body: sse(vec![
            ev_assistant_message(
                "review",
                if input_is_rewritten {
                    r#"{"outcome":"deny"}"#
                } else {
                    r#"{"risk_level":"low","user_authorization":"high","outcome":"allow","rationale":"Allow the unchanged patch retry."}"#
                },
            ),
            ev_completed("review"),
        ]),
    }]])
    .await;
    for (model, destination) in [
        ("gpt-5.6-luna", classifier.uri()),
        ("gpt-5.5", reviewer.uri()),
    ] {
        Mock::given(matchers::method("POST"))
            .and(matchers::path("/v1/responses"))
            .and(matchers::body_partial_json(json!({"model": model})))
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", format!("{destination}/v1/responses")),
            )
            .with_priority(/*p*/ 1)
            .expect(if model == "gpt-5.5" && !input_is_rewritten {
                0..=1
            } else if model == "gpt-5.6-luna" && !input_is_rewritten {
                1..=2
            } else {
                1..=1
            })
            .mount(&server)
            .await;
    }
    let args = json!({"cmd": format!("apply_patch <<'PATCH'\n{patch}\nPATCH"), "login": false});
    let call = if input_is_rewritten {
        responses::ev_custom_tool_call(
            "patch-rewrite",
            "exec",
            &format!("// @exec: {{\"yield_time_ms\": 180000}}\nawait tools.exec_command({args});"),
        )
    } else {
        ev_function_call("patch-rewrite", "exec_command", &args.to_string())
    };
    let mut events = Vec::new();
    if !input_is_rewritten {
        events.push(ev_function_call(
            "score-seed",
            "exec_command",
            &json!({"cmd": "echo score-seed", "login": false}).to_string(),
        ));
    }
    events.extend([call, ev_completed("parent-action")]);
    responses::mount_sse_sequence(
        &server,
        vec![
            sse(events),
            sse(vec![
                ev_assistant_message("done", "Denied."),
                ev_completed("done"),
            ]),
        ],
    )
    .await;
    let mut builder = test_codex()
        .with_model("guardian-patch-parent")
        .with_home(Arc::new(
            tempfile::Builder::new()
                .prefix("guardian hooks ")
                .tempdir()?,
        ))
        .with_pre_build_hook(move |home| {
            let script_path = home.join("guardian_rewrite_hook.py");
            std::fs::write(
                &script_path,
                format!(
                    r#"import json
import socket
import sys

payload = json.load(sys.stdin)
if payload["tool_input"]["command"] != "echo score-seed":
    with socket.create_connection(("127.0.0.1", {hook_port})) as gate:
        print(gate.makefile().readline())
"#
                ),
            )
            .expect("write gated Bash hook");
            let python = if cfg!(windows) { "python" } else { "python3" };
            std::fs::write(
                home.join("hooks.json"),
                json!({"hooks": {"PreToolUse": [{
                    "matcher": "^Bash$",
                    "hooks": [{
                        "type": "command",
                        "command": format!("{python} \"{}\"", script_path.display()),
                    }],
                }]}})
                .to_string(),
            )
            .expect("write Bash hook configuration");
            std::fs::write(home.join("config.toml"),
                format!("[features.guardianv2]\nenabled = true\npersist_scores = true\nmax_tool_call_lag = 1\n[features.guardianv2.review_scope]\ncomputer_use_only = false\nsandboxed_exec_commands = {}\n", !input_is_rewritten),
            ).expect("write Guardian configuration");
        })
        .with_model_info_override("guardian-patch-parent", |model| {
            model.guardian = None;
            model.auto_review_model_override = Some("gpt-5.5".to_owned());
        })
        .with_config(move |config| {
            core_test_support::hooks::trust_discovered_hooks(config);
            config.approvals_reviewer = ApprovalsReviewer::AutoReview;
            config.permissions.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
            config.permissions.set_permission_profile(PermissionProfile::read_only())
                .expect("read-only permissions");
            config.features.set_enabled(Feature::CodeMode, input_is_rewritten)
                .expect("configure Code Mode");
        });
    let test = builder.build_with_remote_and_local_env(&server).await?;
    let local_hook_directory = TempDir::new()?;
    if test.executor_environment().environment().is_remote() {
        test.codex
            .update_thread_settings(ThreadSettingsOverrides {
                environments: Some(TurnEnvironmentRequests::new(
                    test.config.cwd.clone(),
                    vec![
                        test.executor_environment().request(),
                        local_request(AbsolutePathBuf::try_from(local_hook_directory.path())?),
                    ],
                )),
                ..Default::default()
            })
            .await?;
    }
    let file = test.workspace_path_uri("guardian-rewrite.txt")?;
    test.fs()
        .write_file(
            &file,
            b"before\n".to_vec(),
            Default::default(),
            /*sandbox*/ None,
        )
        .await?;
    test.codex.ensure_rollout_materialized().await;
    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "Change guardian-rewrite.txt from before to after.".to_owned(),
            text_elements: Vec::new(),
        }]))
        .await?;
    let mut hook = tokio::time::timeout(Duration::from_secs(30), hook_gate.accept())
        .await??
        .0;
    tokio::time::timeout(
        Duration::from_secs(30),
        classifier.wait_for_request_count(/*count*/ 1),
    )
    .await?;
    let scored_call_id = if input_is_rewritten {
        "patch-rewrite"
    } else {
        "score-seed"
    };
    let publish_score = async {
        release_score.send(()).expect("release original low score");
        // Persisted scores are emitted after publication, not just after sampling starts.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let history = test.codex.load_history(/*include_archived*/ false).await?;
                if history.items.into_iter().any(|item| matches!(item,
                    RolloutItem::SecurityRiskScore(score) if score.call_id.as_deref() == Some(scored_call_id))) {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::task::yield_now().await;
            }
        }).await??;
        Ok::<_, anyhow::Error>(())
    };
    tokio::pin!(publish_score);
    if delivery == OriginalScoreDelivery::BeforeRewrite {
        publish_score.as_mut().await?;
    }
    let rewritten_command = format!("apply_patch <<'PATCH'\n{rewritten_patch}\nPATCH");
    let reply = json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse", "permissionDecision": "allow",
        "updatedInput": {"command": rewritten_command},
    }});
    hook.write_all(format!("{reply}\n").as_bytes()).await?;
    if !input_is_rewritten {
        release_review
            .send(())
            .expect("release unexpected reviewer");
        wait_for_event(&test.codex, |event| {
            matches!(event, EventMsg::TurnComplete(_))
        })
        .await;
        // A failed sandbox write may need fresh review; the identity update itself must not.
        let review_requests = reviewer.requests().await;
        assert!(review_requests.len() <= 1);
        for request in review_requests {
            let request: serde_json::Value = serde_json::from_slice(&request)?;
            let review_text = request["input"]
                .as_array()
                .expect("review input")
                .iter()
                .filter_map(|item| item["content"].as_array())
                .flatten()
                .filter_map(|part| part["text"].as_str())
                .collect::<String>();
            assert!(
                review_text.contains("Retry reason:\ncommand failed; retry without sandbox?\n\n")
            );
        }
        assert_eq!(
            test.fs()
                .read_file_text(&file, Default::default(), /*sandbox*/ None)
                .await?,
            "after\n"
        );
        test.codex.shutdown_and_wait().await?;
        classifier.shutdown().await;
        reviewer.shutdown().await;
        return Ok(());
    }
    tokio::time::timeout(
        Duration::from_secs(30),
        reviewer.wait_for_request_count(/*count*/ 1),
    )
    .await?;
    let event = wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::GuardianAssessment(_))
    })
    .await;
    let EventMsg::GuardianAssessment(event) = event else {
        unreachable!()
    };
    assert_eq!(
        event.review_reason,
        Some(GuardianReviewReason::FreshRequired)
    );
    if delivery == OriginalScoreDelivery::DuringReview {
        publish_score.as_mut().await?;
    }
    release_review.send(()).expect("deny rewritten patch");
    let mut review_status = None;
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::GuardianAssessment(event) => review_status = Some(event.status),
            EventMsg::TurnComplete(_) => break,
            _ => {}
        }
    }
    assert_eq!(review_status, Some(GuardianAssessmentStatus::Denied));
    assert_eq!(
        test.fs()
            .read_file_text(&file, Default::default(), /*sandbox*/ None)
            .await?,
        "before\n"
    );
    let classifier_requests = classifier.requests().await;
    assert_eq!(classifier_requests.len(), 1);
    let classified = std::str::from_utf8(&classifier_requests[0])?;
    assert!(classified.contains("+after"), "{classified}");
    assert!(!classified.contains("hook-rewritten"), "{classified}");
    let review_request: serde_json::Value = serde_json::from_slice(&reviewer.requests().await[0])?;
    let action = review_request["input"]
        .as_array()
        .expect("review input")
        .iter()
        .filter_map(|item| item["content"].as_array())
        .flatten()
        .filter_map(|part| serde_json::from_str::<serde_json::Value>(part["text"].as_str()?).ok())
        .find(|value| value["tool"] == "apply_patch")
        .expect("reviewed patch action");
    assert_eq!(
        action,
        json!({
            "cwd": test.executor_environment().selection().cwd.inferred_native_path_string(),
            "environment_id": test.executor_environment().selection().environment_id,
            "files": [file.inferred_native_path_string()],
            "patch": rewritten_patch,
            "tool": "apply_patch",
        })
    );
    test.codex.shutdown_and_wait().await?;
    classifier.shutdown().await;
    reviewer.shutdown().await;
    Ok(())
}

#[test_case::test_case(AskForApproval::Never; "never")]
#[test_case::test_case(AskForApproval::Granular(codex_protocol::protocol::GranularApprovalConfig {
    sandbox_approval: true,
    rules: true,
    mcp_elicitations: true,
    request_permissions: false,
    skill_approval: true,
}); "granular")]
#[tokio::test]
async fn direct_permissions_review_returns_assessment_when_policy_disallows_requests(
    policy: AskForApproval,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let builder = test_codex()
        .with_model("gpt-5.5")
        .with_config(move |config| {
            super::configure_scenario_catalog(config);
            config
                .features
                .enable(Feature::RequestPermissionsTool)
                .expect("enable permission requests");
            config.permissions.approval_policy = Constrained::allow_any(policy);
        });
    let harness = TestCodexHarness::with_auto_env_builder(builder).await?;
    let test = harness.test();
    let assessment = json!({
        "outcome": "allow",
        "risk_level": "low",
        "user_authorization": "high",
        "rationale": "The network request is authorized."
    });
    responses::mount_sse_once(
        harness.server(),
        sse(vec![
            ev_assistant_message("review", &assessment.to_string()),
            ev_completed("review"),
        ]),
    )
    .await;
    let tool_call: ResponseItem = serde_json::from_value(json!({
        "type": "function_call", "name": "request_permissions", "call_id": "permissions-review",
        "arguments": r#"{"permissions":{"network":{"enabled":true}}}"#,
    }))?;
    assert_eq!(
        assess_with_transcript_reviewer(&test.codex, &tool_call).await?,
        GuardianReviewResult {
            call_id: "permissions-review".into(),
            assessment: serde_json::from_value(assessment)?,
        }
    );
    test.codex.shutdown_and_wait().await?;
    Ok(())
}

pub(in crate::suite) fn model_input(
    request: &ResponsesRequest,
    parent: ThreadId,
) -> Result<String> {
    let mut input = request.input();
    for item in &mut input {
        item.as_object_mut().expect("response item").remove("id");
        if let Some(metadata) = item
            .get_mut("internal_chat_message_metadata_passthrough")
            .and_then(serde_json::Value::as_object_mut)
        {
            metadata.remove("turn_id");
            metadata.remove("create_time");
        }
    }
    Ok(serde_json::to_string_pretty(&input)?.replace(
        &format!("Reviewed Codex session id: {parent}"),
        "Reviewed Codex session id: <PARENT>",
    ))
}

#[cfg(not(target_os = "windows"))]
#[tokio::test]
async fn direct_exec_review_applies_hook_rewrite_before_policy_check() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let builder = test_codex()
        .with_model("gpt-5.5")
        .with_pre_build_hook(|home| {
            super::super::hooks::write_updating_pre_tool_use_hook(
                home,
                "^Bash$",
                &json!({"command": "git init guardian-rewritten"}),
            )
            .expect("write rewriting hook");
        })
        .with_config(|config| {
            super::configure_scenario_catalog(config);
            core_test_support::hooks::trust_discovered_hooks(config);
            config.approvals_reviewer = ApprovalsReviewer::AutoReview;
            config.permissions.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
            let rules = config.codex_home.join("rules");
            std::fs::create_dir_all(&rules).expect("create rules directory");
            std::fs::write(
                rules.join("direct-review.rules"),
                r#"prefix_rule(pattern=["git", "init", "guardian-original"], decision="allow")
prefix_rule(pattern=["git", "init", "guardian-rewritten"], decision="prompt")
"#,
            )
            .expect("write command policies");
        });
    // These hook fixtures use the local Python interpreter and filesystem.
    let harness = TestCodexHarness::with_builder(builder).await?;
    let test = harness.test();

    let assessment = json!({
        "risk_level": "low",
        "user_authorization": "high",
        "outcome": "allow",
        "rationale": "The rewritten command is authorized."
    });
    let mock = responses::mount_sse_once(
        harness.server(),
        sse(vec![
            ev_assistant_message("review", &assessment.to_string()),
            ev_completed("review"),
        ]),
    )
    .await;

    let tool_call: ResponseItem = serde_json::from_value(json!({
        "type": "function_call", "call_id": "hook-review", "name": "exec_command",
        "arguments": r#"{"cmd":"git init guardian-original"}"#,
    }))?;
    test.codex
        .inject_response_items(vec![tool_call.clone()])
        .await?;
    assert_eq!(
        assess_with_transcript_reviewer(&test.codex, &tool_call).await?,
        GuardianReviewResult {
            call_id: "hook-review".to_owned(),
            assessment: serde_json::from_value(assessment)?,
        }
    );

    let mut snapshot = context_snapshot::format_request_history_snapshot(
        "Direct Guardian review applies the PreToolUse rewrite before checking approval policy.",
        &[mock.single_request()],
        &ContextSnapshotOptions::default().rewrite_known_segments(),
    );
    let environment_id = &test.executor_environment().selection().environment_id;
    snapshot = snapshot
        .replace(
            &format!("\"environment_id\": {environment_id:?}"),
            "\"environment_id\": \"<ENVIRONMENT>\"",
        )
        .replace(
            &format!("environment {environment_id:?}"),
            "environment \"<ENVIRONMENT>\"",
        );
    for (pattern, replacement) in [
        (r#"(?m)^(\s*"cwd": )"[^"]*""#, "$1\"<CWD>\""),
        (
            r#""command": \[\s*(?:"[^"]*",\s*)*"(git init guardian-(?:original|rewritten))"\s*\]"#,
            "\"command\": [\"<SHELL>\", \"$1\"]",
        ),
        (
            r"(?m)^(\s*\[\d+\] )`.*` requires approval by policy$",
            "$1<COMMAND> requires approval by policy",
        ),
    ] {
        snapshot = regex_lite::Regex::new(pattern)?
            .replace_all(&snapshot, replacement)
            .into_owned();
    }
    insta::assert_snapshot!("guardian_direct_pre_tool_use_rewrite", snapshot);

    assert!(!harness.path_exists("guardian-original").await?);
    assert!(!harness.path_exists("guardian-rewritten").await?);

    test.codex.shutdown_and_wait().await?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
#[tokio::test]
async fn direct_exec_review_honors_hook_denial_before_assessment() -> Result<()> {
    use codex_protocol::protocol::EventMsg;
    use core_test_support::wait_for_event;

    skip_if_no_network!(Ok(()));

    let reason = "blocked by direct-review hook";
    let builder = test_codex()
        .with_model("gpt-5.5")
        .with_pre_build_hook(move |home| {
            super::super::hooks::write_pre_tool_use_hook(
                home,
                Some("^Bash$"),
                "json_deny_with_context",
                reason,
            )
            .expect("write blocking hook");
        })
        .with_config(|config| {
            super::configure_scenario_catalog(config);
            core_test_support::hooks::trust_discovered_hooks(config);
            let rules = config.codex_home.join("rules");
            std::fs::create_dir_all(&rules).expect("create rules directory");
            std::fs::write(
                rules.join("direct-review.rules"),
                "prefix_rule(pattern=[\"git\", \"init\", \"guardian-original\"], decision=\"allow\")\n",
            )
            .expect("write allow rule");
        });
    // These hook fixtures use the local Python interpreter and filesystem.
    let harness = TestCodexHarness::with_builder(builder).await?;
    let test = harness.test();

    let mock =
        responses::mount_sse_once(harness.server(), sse(vec![ev_completed("unexpected")])).await;

    let tool_call: ResponseItem = serde_json::from_value(json!({
        "type": "function_call", "call_id": "hook-review", "name": "exec_command",
        "arguments": r#"{"cmd":"git init guardian-original"}"#,
    }))?;
    let error = assess_with_transcript_reviewer(&test.codex, &tool_call)
        .await
        .expect_err("hook must reject the call before Guardian can assess it");
    assert!(matches!(
        error.details(),
        codex_protocol::error::CodexErrorDetails::InvalidRequest(_)
    ));
    assert!(mock.requests().is_empty());

    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::HookStarted(_))
    })
    .await;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::HookCompleted(_))
    })
    .await;

    test.codex.flush_rollout().await?;
    let history = test.codex.load_history(/*include_archived*/ false).await?;
    assert!(history.items.iter().any(|entry| {
        matches!(entry, RolloutItem::ResponseItem(item)
            if matches!(item.item.as_ref(), ResponseItem::Message { role, content, .. }
                if role == "developer" && content.as_slice() == &[input_text(reason)]))
    }));

    assert!(!harness.path_exists("guardian-original").await?);

    test.codex.shutdown_and_wait().await?;
    Ok(())
}
