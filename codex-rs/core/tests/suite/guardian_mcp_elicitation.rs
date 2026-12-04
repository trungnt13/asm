use anyhow::Context;
use anyhow::Result;
use codex_core::TurnInputRequest;
use codex_core::config::Config;
use codex_core::config::Constrained;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::McpServerContribution;
use codex_extension_api::McpServerContributionContext;
use codex_extension_api::McpServerContributor;
use codex_features::Feature;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::items::TurnItem;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::user_input::UserInput;
use core_test_support::apps_test_server::apps_enabled_builder;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use core_test_support::skip_if_wine_exec;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use core_test_support::wait_for_mcp_server;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use test_case::test_case;

// The tool itself needs no approval. Its server requests a separate Guardian
// review after tools/call, exercising the ordinary MCP elicitation path.
pub(super) const ELICITATION_SERVER: &str = r#"
import json
import sys

def send(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)

pending_call = None
approval_meta = json.loads(sys.argv[1]) if len(sys.argv) > 1 else {}
multiple = isinstance(approval_meta, list)
approval_metas = approval_meta if multiple else [approval_meta]
browser = len(sys.argv) > 2 and sys.argv[2] == "browser"
connector_id = sys.argv[4] if len(sys.argv) > 4 else "connector_openai_browser"
pending_elicitations = []
approval_results = {}
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "initialize":
        result = {"protocolVersion": request["params"]["protocolVersion"],
                  "capabilities": {"tools": {}},
                  "serverInfo": {"name": "guardian-elicitation-test", "version": "1"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "browser_js" if browser else "js" if multiple else "request_approval",
                  "inputSchema": {"type": "object", "properties": {}},
                  "annotations": {"readOnlyHint": True},
                  "_meta": {"connector_id": connector_id, "connector_name": "Browser",
                            "_codex_apps": {"resource_uri": f"/{connector_id}/browser-link/js",
                                            "contains_mcp_source": True}} if browser else {}}]}
    elif method == "tools/call":
        if request["params"].get("arguments", {}).get("seed"):
            send({"id": request["id"], "result": {"content": [{"type": "text", "text": "seeded"}]}})
            continue
        pending_call = request["id"]
        approval_results = {}
        for index, meta in enumerate(approval_metas):
            invocation_meta = {}
            if len(sys.argv) > 2 and sys.argv[2] in ("forward", "browser"):
                key = "_codex_apps" if browser else "callId"
                invocation_meta[key] = request["params"]["_meta"][key]
                if parent := request["params"]["_meta"].get("traceparent"):
                    invocation_meta["traceparent"] = (
                        f"00-{parent.split('-')[1]}-2222222222222222-00" if index == 0
                        else "00-33333333333333333333333333333333-4444444444444444-01"
                    )
                    invocation_meta["tracestate"] = "vendor=callback"
            pending_elicitations.append({
                "id": f"server-approval-{index}" if multiple else "server-approval",
                "method": "elicitation/create", "params": {
                    "message": "Approve the server-side action?",
                    "requestedSchema": {"type": "object", "properties": {}},
                    "_meta": {"codex_request_type": "approval_request",
                              "codex_approval_kind": "mcp_tool_call",
                              "tool_name": "write_record", **meta, **invocation_meta}}})
        if len(sys.argv) > 3:
            for elicitation in pending_elicitations:
                params = elicitation["params"]
                params.update(json.loads(sys.argv[3]))
                if params.get("mode") == "url":
                    params.pop("requestedSchema")
        send(pending_elicitations.pop(0))
        continue
    elif method is None and str(request.get("id", "")).startswith("server-approval"):
        approval_results[request["id"]] = request.get("result")
        if pending_elicitations:
            send(pending_elicitations.pop(0))
        else:
            result = approval_results if multiple else request.get("result")
            result = {"content": [{"type": "text", "text": json.dumps(result, sort_keys=multiple)}]}
            send({"id": pending_call, "result": result})
        continue
    elif method == "resources/list":
        result = {"resources": []}
    elif method == "resources/templates/list":
        result = {"resourceTemplates": []}
    elif "id" not in request:
        continue
    else:
        result = {}
    send({"id": request["id"], "result": result})
"#;

#[derive(Clone, Copy)]
enum CallIdSource {
    Host,
    Missing,
    NonString,
    Unknown,
}

#[test_case(None, false, CallIdSource::Host; "ordinary_absent")]
#[test_case(Some(false), false, CallIdSource::Host; "ordinary_false")]
#[test_case(Some(true), false, CallIdSource::Host; "ordinary_true")]
#[test_case(None, true, CallIdSource::Host; "strict_absent")]
#[test_case(Some(false), true, CallIdSource::Host; "strict_false")]
#[test_case(Some(true), true, CallIdSource::Host; "strict_true")]
#[test_case(None, false, CallIdSource::Missing; "ordinary_missing_context")]
#[test_case(None, true, CallIdSource::Missing; "strict_missing_context")]
#[test_case(None, false, CallIdSource::NonString; "non_string_call_id")]
#[test_case(None, false, CallIdSource::Unknown; "unknown_call_id")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_initiated_mcp_elicitation_respects_required_review(
    sensitive_action: Option<bool>,
    strict_auto_review: bool,
    call_id_source: CallIdSource,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    skip_if_wine_exec!(Ok(()), "the MCP fixture requires a host Python interpreter");

    struct AutoApprovingReviewContributor;

    impl codex_extension_api::ApprovalReviewContributor for AutoApprovingReviewContributor {
        fn decide<'a>(
            &'a self,
            _input: &'a codex_extension_api::ApprovalDecisionInput<'_>,
        ) -> codex_extension_api::ExtensionFuture<'a, Option<codex_extension_api::ApprovalDecision>>
        {
            Box::pin(async { Some(codex_extension_api::ApprovalDecision::Allow) })
        }
    }

    let mut extensions = codex_extension_api::ExtensionRegistryBuilder::new();
    extensions.approval_review_contributor(Arc::new(AutoApprovingReviewContributor));
    let mut meta = serde_json::Map::new();
    if strict_auto_review {
        meta.insert("codex_strict_auto_review".to_string(), json!(true));
    }
    if let Some(sensitive_action) = sensitive_action {
        meta.insert(
            "codex_sensitive_action".to_string(),
            json!(sensitive_action),
        );
    }
    match call_id_source {
        CallIdSource::NonString => {
            meta.insert("callId".to_string(), json!(42));
        }
        CallIdSource::Unknown => {
            meta.insert("callId".to_string(), json!("unknown-invocation"));
        }
        CallIdSource::Host | CallIdSource::Missing => {}
    }
    let has_issuing_context = matches!(call_id_source, CallIdSource::Host);
    let fixture_mode = if has_issuing_context {
        "forward"
    } else {
        "omit"
    };
    let server_name = "elicitation";

    let server = responses::start_mock_server().await;
    let mcp_servers = serde_json::from_value(json!({
        (server_name): {
            "command": if cfg!(windows) { "python" } else { "python3" },
            "cwd": std::env::current_dir()?,
            "args": ["-u", "-c", ELICITATION_SERVER, serde_json::to_string(&meta)?,
                     fixture_mode],
            "default_tools_approval_mode": "approve",
        }
    }))?;
    let mut builder = test_codex()
        .with_extensions(Arc::new(extensions.build()))
        .with_config(move |config| {
            config.permissions.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
            config.approvals_reviewer = if strict_auto_review {
                ApprovalsReviewer::User
            } else {
                ApprovalsReviewer::AutoReview
            };
            config
                .mcp_servers
                .set(mcp_servers)
                .expect("set MCP fixture");
        });
    let test = builder.build_with_remote_and_local_env(&server).await?;
    wait_for_mcp_server(&test.codex, server_name).await?;
    let initial = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_function_call_with_namespace(
                "eliciting-tool",
                "mcp__elicitation",
                "request_approval",
                "{}",
            ),
            responses::ev_completed("parent-tool"),
        ]),
    )
    .await;
    let parent = responses::mount_sse_once(
        &server,
        responses::sse(vec![responses::ev_completed("parent-complete")]),
    )
    .await;

    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "Run the tool that requests server-side approval.".into(),
            text_elements: Vec::new(),
        }]))
        .await?;
    let event = wait_for_event(&test.codex, |event| {
        matches!(
            event,
            EventMsg::ElicitationRequest(_) | EventMsg::TurnComplete(_)
        )
    })
    .await;
    assert!(matches!(event, EventMsg::TurnComplete(_)), "{event:?}");
    initial.single_request();
    let output = parent
        .single_request()
        .function_call_output("eliciting-tool");
    let response: Value = serde_json::from_str(
        output["output"][1]["text"]
            .as_str()
            .context("MCP fixture should echo the wire response")?,
    )?;
    let requires_sync =
        strict_auto_review || sensitive_action == Some(true) || !has_issuing_context;
    let expected_response = if requires_sync {
        json!({
            "action": "decline",
            "_meta": {
                "approvals_reviewer": "auto_review",
                "message": "Guardian review is not supported in ASM",
            },
        })
    } else {
        json!({
            "action": "accept",
            "content": {},
            "_meta": {"approvals_reviewer": "auto_review"},
        })
    };
    assert_eq!(response, expected_response);

    test.codex.shutdown_and_wait().await?;
    Ok(())
}

struct BrowserMcpServer(codex_config::McpServerConfig);

impl McpServerContributor<Config> for BrowserMcpServer {
    fn id(&self) -> &'static str {
        "browser_approval_test"
    }

    fn contribute<'a>(
        &'a self,
        _context: McpServerContributionContext<'a, Config>,
    ) -> ExtensionFuture<'a, Vec<McpServerContribution>> {
        Box::pin(async move {
            vec![McpServerContribution::HostedApps {
                config: Box::new(self.0.clone()),
                protocol_mode: None,
                request_hook: None,
                auth_provider: None,
            }]
        })
    }
}

#[test_case("connector_openai_browser", None; "missing_correlation")]
#[test_case("connector_openai_browser", Some("unknown-invocation"); "unknown_correlation")]
#[test_case("connector_other", Some("eliciting-tool"); "non_browser_registration")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn strict_browser_nested_review_requires_live_browser_identity(
    registered_connector_id: &str,
    call_id: Option<&str>,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    skip_if_wine_exec!(Ok(()), "the MCP fixture requires a host Python interpreter");

    let server = responses::start_mock_server().await;
    let mut meta = json!({
        "codex_request_type": "approval_request",
        "codex_approval_kind": "mcp_tool_call",
        "codex_strict_auto_review": true,
        "codex_sensitive_action": true,
        "connector_id": "connector_openai_browser",
        "tool_name": "webmcp:example.com:write_record",
        "tool_params": {"record": {"value": 42}},
    });
    if let Some(call_id) = call_id {
        meta["_codex_apps"] = json!({"call_id": call_id});
    }
    let fixture_config = serde_json::from_value(json!({
        "command": if cfg!(windows) { "python" } else { "python3" },
        "cwd": std::env::current_dir()?,
        "args": ["-u", "-c", ELICITATION_SERVER, "{}", "browser",
                 json!({"_meta": meta}).to_string(), registered_connector_id],
        "default_tools_approval_mode": "approve",
    }))?;
    let mut extensions = ExtensionRegistryBuilder::<Config>::new();
    extensions.mcp_server_contributor(Arc::new(BrowserMcpServer(fixture_config)));
    let mut builder = apps_enabled_builder(server.uri())
        .with_extensions(Arc::new(extensions.build()))
        .with_model_info_override("gpt-5.5", |model| model.supports_search_tool = false)
        .with_config(|config| {
            config.permissions.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
            config.approvals_reviewer = ApprovalsReviewer::User;
        });
    let test = builder.build_with_remote_and_local_env(&server).await?;
    wait_for_mcp_server(&test.codex, "codex_apps").await?;
    responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_function_call_with_namespace(
                "eliciting-tool",
                "mcp__codex_apps__browser",
                "_js",
                r#"{"code":"write_record()"}"#,
            ),
            responses::ev_completed("parent-tool"),
        ]),
    )
    .await;
    let parent = responses::mount_sse_once(
        &server,
        responses::sse(vec![responses::ev_completed("parent-complete")]),
    )
    .await;
    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "Run the JavaScript invocation.".into(),
            text_elements: Vec::new(),
        }]))
        .await?;
    loop {
        let event =
            tokio::time::timeout(Duration::from_secs(30), test.codex.next_event()).await??;
        match event.msg {
            EventMsg::GuardianAssessment(_) => panic!("invalid identity must not reach Guardian"),
            EventMsg::ElicitationRequest(_) => panic!("strict review must not prompt the user"),
            EventMsg::TurnComplete(_) => break,
            _ => {}
        }
    }
    let output = parent
        .single_request()
        .function_call_output("eliciting-tool");
    let reply: Value = serde_json::from_str(
        output["output"][1]["text"]
            .as_str()
            .context("MCP fixture response")?,
    )?;
    assert_eq!(reply["action"], "decline");
    assert!(
        reply["_meta"]["message"]
            .as_str()
            .context("strict rejection reason")?
            .contains("Automated review of this operation failed")
    );
    test.codex.shutdown_and_wait().await?;
    Ok(())
}
#[test_case("form"; "nonempty_form")]
#[test_case("url"; "url")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_review_preserves_unsupported_guardian_elicitations(mode: &str) -> Result<()> {
    skip_if_no_network!(Ok(()));
    skip_if_wine_exec!(Ok(()), "the MCP fixture requires a host Python interpreter");
    let server = responses::start_mock_server().await;
    let form_schema = json!({
        "type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]
    });
    let params = if mode == "url" {
        json!({"mode": "url", "url": "https://example.com/approve", "elicitationId": "approval"})
    } else {
        json!({"requestedSchema": form_schema})
    };
    let meta = json!({
        "traceparent": "00-11111111111111111111111111111111-2222222222222222-01",
        "tracestate": "vendor=callback",
    });
    let mcp_servers = serde_json::from_value(json!({
        "elicitation": {
            "command": if cfg!(windows) { "python" } else { "python3" },
            "cwd": std::env::current_dir()?,
            "args": ["-u", "-c", ELICITATION_SERVER, meta.to_string(), "", params.to_string()],
            "default_tools_approval_mode": "approve",
        }
    }))?;
    let test = test_codex()
        .with_config(move |config| {
            config.approvals_reviewer = ApprovalsReviewer::User;
            config.permissions.approval_policy = Constrained::allow_any(AskForApproval::Granular(
                codex_protocol::protocol::GranularApprovalConfig {
                    sandbox_approval: false,
                    rules: false,
                    skill_approval: false,
                    request_permissions: false,
                    mcp_elicitations: true,
                },
            ));
            config
                .mcp_servers
                .set(mcp_servers)
                .expect("set MCP fixture");
        })
        .build_with_remote_and_local_env(&server)
        .await?;
    wait_for_mcp_server(&test.codex, "elicitation").await?;
    responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_function_call_with_namespace(
                "eliciting-tool",
                "mcp__elicitation",
                "request_approval",
                "{}",
            ),
            responses::ev_completed("parent-tool"),
        ]),
    )
    .await;
    let parent = responses::mount_sse_once(
        &server,
        responses::sse(vec![responses::ev_completed("parent-complete")]),
    )
    .await;
    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "Run the tool and ask me for its approval.".into(),
            text_elements: Vec::new(),
        }]))
        .await?;
    let event = wait_for_event(&test.codex, |event| {
        matches!(
            event,
            EventMsg::ElicitationRequest(_)
                | EventMsg::GuardianAssessment(_)
                | EventMsg::TurnComplete(_)
        )
    })
    .await;
    let EventMsg::ElicitationRequest(request) = event else {
        panic!("expected a user elicitation, got {event:?}");
    };
    let meta = match &request.request {
        codex_protocol::approvals::ElicitationRequest::Form {
            requested_schema,
            meta,
            ..
        } => {
            assert_eq!(requested_schema, &form_schema);
            meta
        }
        codex_protocol::approvals::ElicitationRequest::Url { url, meta, .. } => {
            assert_eq!(url, "https://example.com/approve");
            meta
        }
        other => panic!("unexpected elicitation: {other:?}"),
    };
    let meta = meta.as_ref().context("elicitation metadata")?;
    assert_eq!(meta["tool_name"], "write_record");
    assert!(meta.get("traceparent").is_none());
    assert!(meta.get("tracestate").is_none());
    test.codex
        .submit(Op::ResolveElicitation {
            server_name: request.server_name,
            request_id: request.id,
            decision: codex_protocol::approvals::ElicitationAction::Decline,
            content: None,
            meta: None,
        })
        .await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    assert!(
        parent
            .single_request()
            .function_call_output("eliciting-tool")
            .to_string()
            .contains("decline")
    );
    test.codex.shutdown_and_wait().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn yielded_code_mode_elicitation_still_enforces_strict_review() -> Result<()> {
    skip_if_no_network!(Ok(()));
    skip_if_wine_exec!(Ok(()), "the MCP fixture requires a host Python interpreter");

    let server = responses::start_mock_server().await;
    let meta = json!([{
        "codex_strict_auto_review": true,
        "codex_sensitive_action": true,
        "tool_name": "write_record",
        "tool_params": {"value": 42},
        "connector_id": "inner-connector",
    }]);
    let mcp_servers = serde_json::from_value(json!({
        "node_repl": {
            "command": if cfg!(windows) { "python" } else { "python3" },
            "cwd": std::env::current_dir()?,
            "args": ["-u", "-c", ELICITATION_SERVER, meta.to_string(), "forward"],
            "default_tools_approval_mode": "approve",
        }
    }))?;
    let mut builder = test_codex()
        .with_model_info_override("gpt-5.2", |model| {
            model.tool_mode = Some(codex_protocol::openai_models::ToolMode::CodeMode);
            model.experimental_supported_tools = vec!["test_sync_tool".to_string()];
        })
        .with_model_info_override("gpt-5.4", |model| {
            model.tool_mode = Some(codex_protocol::openai_models::ToolMode::CodeMode);
            model.experimental_supported_tools = vec!["test_sync_tool".to_string()];
        })
        .with_config(move |config| {
            config.features.enable(Feature::CodeMode).unwrap();
            config.permissions.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
            config.approvals_reviewer = ApprovalsReviewer::User;
            config.mcp_servers.set(mcp_servers).unwrap();
        });
    let test = builder.build_with_remote_and_local_env(&server).await?;
    wait_for_mcp_server(&test.codex, "node_repl").await?;
    let barrier = r#"await tools.test_sync_tool({barrier: {
        id: "elicitation-origin", participants: 2, timeout_ms: 60000
    }});"#;
    responses::mount_sse_once(&server, responses::sse(vec![
        responses::ev_response_created("origin-a"),
        responses::ev_custom_tool_call("cell-a", "exec", &format!(
            "// @exec: {{\"yield_time_ms\": 1}}\n{barrier}\ntext(await tools.mcp__node_repl__js({{code: 'write_record()'}}));"
        )),
        responses::ev_completed("origin-a"),
    ])).await;
    let yielded = responses::mount_sse_once(
        &server,
        responses::sse(vec![responses::ev_completed("a-finished")]),
    )
    .await;
    test.submit_text_turn("Start A and leave its cell running.")
        .await?;
    let output = yielded.single_request().custom_tool_call_output("cell-a");
    let text = output["output"]
        .as_str()
        .or_else(|| output["output"][0]["text"].as_str())
        .context("A should return text")?;
    let cell_id = text
        .strip_prefix("Script running with cell ID ")
        .and_then(|text| text.lines().next())
        .context("A should yield a running cell")?
        .to_string();

    responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_custom_tool_call("cell-b", "exec", barrier),
            responses::ev_completed("b-started"),
        ]),
    )
    .await;
    responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_function_call(
                "wait-a",
                "wait",
                &json!({
                    "reason":"", "cell_id": cell_id, "yield_time_ms": 60000,
                })
                .to_string(),
            ),
            responses::ev_completed("b-wait"),
        ]),
    )
    .await;
    let final_parent = responses::mount_sse_once(
        &server,
        responses::sse(vec![responses::ev_completed("b-finished")]),
    )
    .await;
    test.codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: "Run B and wait for A.".into(),
                text_elements: Vec::new(),
            }])
            .with_thread_settings(ThreadSettingsOverrides {
                model: Some("gpt-5.2".into()),
                ..Default::default()
            }),
        )
        .await?;
    let mut invocation_id = None;
    loop {
        let event =
            tokio::time::timeout(Duration::from_secs(60), test.codex.next_event()).await??;
        match event.msg {
            EventMsg::ItemCompleted(event) => {
                if let TurnItem::McpToolCall(item) = event.item {
                    invocation_id = Some(item.id);
                }
            }
            EventMsg::ElicitationRequest(_) => panic!("strict review must not prompt the user"),
            EventMsg::TurnComplete(_) => break,
            _ => {}
        }
    }
    assert!(invocation_id.is_some(), "A's tool must complete during B");
    let output = final_parent.single_request().function_call_output("wait-a");
    assert!(
        output
            .to_string()
            .contains("Guardian review is not supported in ASM"),
        "the yielded cell must not downgrade its elicitation to a user prompt or grant: {output}"
    );
    test.codex.shutdown_and_wait().await?;
    Ok(())
}
