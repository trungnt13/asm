use super::ConfirmedInterrupt;
use super::ExternalSession;
use super::Linkage;
use super::RuntimeProcess;
use super::cursor::reported_usage;
use super::events;
use crate::session::TokenUsageContext;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use anyhow::Context;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::TokenUsage;
use codex_protocol::protocol::WarningEvent;
use serde_json::Value;

#[tracing::instrument(skip_all)]
pub(super) async fn complete_response(
    session: &Session,
    turn: &TurnContext,
    runtime: &mut ExternalSession,
    native_runtime: NativeRuntime,
    mut stream: events::MessageStream,
    outcome: codex_external_runtime::ExternalTurnOutcome,
    generation: Option<u64>,
) -> anyhow::Result<()> {
    let interrupted = outcome.interrupted;
    let failure = outcome.failure;
    let has_result = outcome.result.is_some();
    let result = outcome.result.unwrap_or(Value::Null);
    let settings = &turn.initial_settings;
    let cursor = native_runtime == NativeRuntime::CursorAgent;
    let cumulative_usage = native_runtime == NativeRuntime::ClaudeCode;
    if has_result && cumulative_usage && stream.results.is_empty() {
        stream.results.push(result.clone());
    }
    let mut budget_error = None;
    for response in &stream.results {
        let usage = runtime.measure_usage_delta(response);
        if usage.is_none() {
            session.send_event(turn, EventMsg::Warning(WarningEvent {
                message: "Claude token usage is unavailable for this response: the first result after resume or missing/reset cumulative counters cannot be counted safely.".to_owned(),
            })).await;
        }
        let response_id = response["uuid"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        session
            .record_observed_response_completed(
                turn,
                /*sampling_settings*/ None,
                &response_id,
                usage.as_ref(),
                /*usage_metadata*/ None,
            )
            .await;
        if let Err(error) = session
            .record_token_usage_info(
                turn,
                settings,
                crate::client_common::SamplingUsage {
                    provider: usage,
                    charge: Default::default(),
                },
                TokenUsageContext::SpendingOnly,
            )
            .await
        {
            budget_error.get_or_insert(error);
        }
    }
    if !has_result && cumulative_usage {
        runtime.usage_baseline = None;
    }
    if cursor {
        let usage = reported_usage(&result);
        if has_result && usage.is_none() && !interrupted {
            session
                .send_event(
                    turn,
                    EventMsg::Warning(WarningEvent {
                        message: "Cursor SDK did not report token usage for this response."
                            .to_owned(),
                    }),
                )
                .await;
        }
        budget_error = record_native_spending_usage(session, turn, result["uuid"].as_str(), usage)
            .await
            .err();
    } else if native_runtime == NativeRuntime::Agy && has_result {
        let response_id = uuid::Uuid::new_v4().to_string();
        let usage = agy_usage_delta(&mut runtime.checkpoint.agy_usage, &result);
        if usage.is_none() {
            session
                .send_event(turn, EventMsg::Warning(WarningEvent {
                    message: "Antigravity token usage is unavailable: cumulative counters or their previous baseline could not be verified.".to_owned(),
                }))
                .await;
        }
        budget_error = record_native_spending_usage(session, turn, Some(&response_id), usage)
            .await
            .err();
    } else if cumulative_usage {
        let model_context_window = stream.context.as_ref().and_then(|context| {
            result["modelUsage"].get(&context.model)?["contextWindow"]
                .as_i64()
                .filter(|window| *window > 0 && context.usage.input_tokens <= *window)
        });
        if stream.context.is_none() || model_context_window.is_none() {
            session.send_event(turn, EventMsg::Warning(WarningEvent {
                message: "Claude context fill is unavailable: the latest main request usage or its model context window was not reported.".to_owned(),
            })).await;
        }
        session
            .set_reported_context_usage(
                stream
                    .context
                    .map(|context| context.usage)
                    .unwrap_or_default(),
                model_context_window,
            )
            .await;
    }
    let budget_result = budget_error.map_or(Ok(()), Err);
    session
        .send_token_count_event(turn, stream.output_tps)
        .await;
    session.flush_rollout().await?;
    if !interrupted && let Some(mailbox) = turn.extension_data.remove::<super::CursorMailbox>() {
        mailbox.confirm(&result, &mut runtime.checkpoint)?;
    }
    let successful = !interrupted && failure.is_none();
    if cursor && successful && matches!(runtime.linkage, Linkage::Saved) {
        let checkpoint = result["checkpoint"]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("Cursor SDK did not confirm the saved conversation checkpoint")?;
        runtime.checkpoint.cursor_checkpoint = Some(checkpoint.to_owned());
    }
    save_reconciled_checkpoint(runtime, generation, successful)?;
    if interrupted {
        if let Err(error) = budget_result {
            tracing::warn!(%error, "Native interrupted-turn accounting failed");
        }
        return Err(ConfirmedInterrupt.into());
    }
    if let Some(failure) = failure {
        if let Err(error) = budget_result {
            tracing::warn!(%error, "Native failed-turn accounting failed");
        }
        return Err(failure.into());
    }
    budget_result?;
    Ok(())
}

pub(super) fn agy_usage_delta(
    baseline: &mut Option<TokenUsage>,
    result: &Value,
) -> Option<TokenUsage> {
    let current = agy_reported_usage(result);
    let previous = std::mem::replace(baseline, current)?;
    let current = baseline.as_ref()?;
    let diff = |current: i64, old: i64| current.checked_sub(old).filter(|delta| *delta >= 0);
    let uncached = diff(current.non_cached_input(), previous.non_cached_input())?;
    let cached = diff(current.cached_input_tokens, previous.cached_input_tokens)?;
    let input = uncached.checked_add(cached)?;
    let output = diff(current.output_tokens, previous.output_tokens)?;
    let reasoning = diff(
        current.reasoning_output_tokens,
        previous.reasoning_output_tokens,
    )
    .filter(|value| *value <= output)?;
    Some(TokenUsage {
        input_tokens: input,
        cached_input_tokens: cached,
        cache_write_input_tokens: 0,
        output_tokens: output,
        reasoning_output_tokens: reasoning,
        total_tokens: input.checked_add(output)?,
        codex_rollout_budget_units: None,
    })
}

fn agy_reported_usage(result: &Value) -> Option<TokenUsage> {
    let usage = &result["usage"];
    let count = |field: &str| usage[field].as_i64().filter(|count| *count >= 0);
    let cached_input_tokens = count("cache_read_tokens")?;
    let input_tokens = count("input_tokens")?.checked_add(cached_input_tokens)?;
    let output_tokens = count("output_tokens")?;
    let reasoning_output_tokens =
        count("thinking_tokens").filter(|count| *count <= output_tokens)?;
    Some(TokenUsage {
        input_tokens,
        cached_input_tokens,
        cache_write_input_tokens: 0,
        output_tokens,
        reasoning_output_tokens,
        total_tokens: input_tokens.checked_add(output_tokens)?,
        codex_rollout_budget_units: None,
    })
}

#[tracing::instrument(skip_all)]
pub(super) async fn record_native_spending_usage(
    session: &Session,
    turn: &TurnContext,
    response_id: Option<&str>,
    usage: Option<TokenUsage>,
) -> CodexResult<()> {
    if let Some(response_id) = response_id {
        session
            .record_observed_response_completed(
                turn,
                /*sampling_settings*/ None,
                response_id,
                usage.as_ref(),
                /*usage_metadata*/ None,
            )
            .await;
    }
    let result = session
        .record_token_usage_info(
            turn,
            &turn.initial_settings,
            crate::client_common::SamplingUsage {
                provider: usage.clone(),
                charge: Default::default(),
            },
            TokenUsageContext::SpendingOnly,
        )
        .await;
    // Keep spending counters for the status line, but never treat them as context fill.
    if usage.is_some() || session.token_usage_info().await.is_some() {
        session
            .set_reported_context_usage(
                usage.unwrap_or_default(),
                /*model_context_window*/ None,
            )
            .await;
    }
    result
}

pub(super) fn save_reconciled_checkpoint(
    runtime: &mut ExternalSession,
    generation: Option<u64>,
    successful: bool,
) -> anyhow::Result<()> {
    runtime.foreground_idle = true;
    let checkpoint = &mut runtime.checkpoint;
    let linkage = &runtime.linkage;
    let path = &runtime.checkpoint_path;
    match &runtime.runtime {
        RuntimeProcess::Claude(process) => process.commit_projection(
            generation.unwrap_or_else(|| process.completed_generation()),
            |clean, fork_point| {
                checkpoint.in_flight = !clean;
                checkpoint.fork_point = if successful { fork_point } else { None };
                linkage.save(checkpoint, path)
            },
        ),
        RuntimeProcess::Cursor(_) | RuntimeProcess::Agy(_) => {
            if let RuntimeProcess::Agy(process) = &runtime.runtime
                && successful
            {
                let session_id = process.session_id();
                anyhow::ensure!(
                    !session_id.is_empty(),
                    "Antigravity print omitted its session ID"
                );
                checkpoint.session_id = session_id.to_owned();
            }
            checkpoint.in_flight = !successful;
            checkpoint.fork_point = None;
            linkage.save(checkpoint, path)
        }
    }
}
