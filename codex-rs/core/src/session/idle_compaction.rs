use std::sync::Arc;
use std::time::Duration;

use codex_analytics::CompactionPhase;
use codex_login::AuthOwner;
use codex_model_provider::RemoteCompactionSupport;
use codex_model_provider::provider_uses_first_party_auth_path;
use codex_otel::auth_storage::AuthStorageOriginator;
use codex_protocol::ContextWindowId;
use codex_protocol::auth::AuthMode;
use codex_protocol::protocol::SessionSource;
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::client::ModelClientSession;
use crate::compact::AutoCompactionDisabled;
use crate::compact_remote_v2::BackgroundCompactionCandidate;
use crate::compact_remote_v2::capture_background_input;
use crate::compact_remote_v2::run_background_compaction;
use crate::context::world_state::WorldState;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnContext;
use crate::state::SessionState;

// A read on the direct Responses API refreshes 30-minute coverage, not 12-hour coverage.
// Count from request start, not its later completion.
const WARM_WINDOW: Duration = Duration::from_secs(30 * 60);

pub(in crate::session) struct SamplingWitness {
    started: Instant,
    previous_response_id: Option<String>,
    owner: Option<AuthOwner>,
}

struct IdleSnapshot {
    history_version: u64,
    history_len: usize,
    window_id: ContextWindowId,
    owner: Option<AuthOwner>,
}

impl IdleSnapshot {
    fn matches(&self, sess: &Session, state: &SessionState) -> bool {
        !state.shutting_down
            && state.history.history_version() == self.history_version
            && state.history.annotated_items().len() == self.history_len
            && state.auto_compact_window_ids().window_id == self.window_id
            && sess.services.model_client.auth_owner() == self.owner
    }
}

pub(super) struct IdleSeed {
    snapshot: Arc<IdleSnapshot>,
    step: Arc<StepContext>,
    world_state: Arc<WorldState>,
    deadline: Instant,
    routing_token: Option<String>,
}

pub(super) struct IdleJob {
    snapshot: Arc<IdleSnapshot>,
    config: (Option<u8>, u64),
    model: (String, Option<String>),
    cancellation: CancellationToken,
    pending: Option<oneshot::Receiver<Box<BackgroundCompactionCandidate>>>,
    ready: Option<Box<BackgroundCompactionCandidate>>,
}

impl IdleJob {
    pub(super) fn freeze(&mut self) {
        if let Some(mut pending) = self.pending.take() {
            self.ready = pending.try_recv().ok();
            self.cancellation.cancel();
        }
    }
}

impl Drop for IdleJob {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

#[tracing::instrument(skip_all)]
pub(in crate::session) async fn observe_sampling(
    sess: &Session,
    step: &StepContext,
) -> Option<SamplingWitness> {
    let turn = &step.turn;
    turn.config.idle_compaction_min_percent?;
    if !matches!(
        turn.session_source,
        SessionSource::Cli | SessionSource::VSCode
    ) || turn.realtime_active
        || !matches!(
            step.settings.model_info.slug.as_str(),
            "gpt-6.2-sol" | "gpt-6.2-astra"
        )
        || !matches!(
            turn.provider.capabilities().remote_compaction,
            RemoteCompactionSupport::V2
        )
        || !turn.provider.info().is_openai()
        || !provider_uses_first_party_auth_path(turn.provider.info())
        || sess.services.auth_manager.auth_mode() != Some(AuthMode::ApiKey)
        || sess
            .services
            .thread_extension_data
            .get::<AutoCompactionDisabled>()
            .is_some()
    {
        return None;
    }
    let auth = turn.provider.auth().await?;
    if auth.auth_mode() != AuthMode::ApiKey
        || !turn
            .provider
            .api_provider_for_auth(Some(&auth))
            .is_ok_and(|provider| {
                provider.base_url.trim_end_matches('/') == "https://api.openai.com/v1"
            })
    {
        return None;
    }
    let mut state = sess.state.lock().await;
    state.async_compaction.idle_seed = None;
    Some(SamplingWitness {
        started: Instant::now(),
        previous_response_id: state
            .latest_token_usage_record
            .as_ref()
            .map(|record| record.response_id.clone()),
        owner: sess.services.model_client.auth_owner(),
    })
}

#[tracing::instrument(skip_all)]
pub(in crate::session) async fn record_final_sample(
    sess: &Session,
    step: &Arc<StepContext>,
    world_state: &Arc<WorldState>,
    client: &ModelClientSession,
    witness: SamplingWitness,
) {
    let (Some(percent), Some(window)) = (
        step.turn.config.idle_compaction_min_percent,
        step.settings.model_info.usable_context_window(),
    ) else {
        return;
    };
    let mut state = sess.state.lock().await;
    let Some(record) = state.latest_token_usage_record.as_ref() else {
        return;
    };
    if record.turn_id != step.turn.sub_id
        || Some(&record.response_id) == witness.previous_response_id.as_ref()
        || record.usage.input_tokens <= 0
        || i128::from(record.usage.cached_input_tokens) * 100
            < i128::from(record.usage.input_tokens) * 90
        || i128::from(state.get_total_token_usage()) * 100
            < i128::from(window) * i128::from(percent)
        || sess.services.model_client.auth_owner() != witness.owner
    {
        return;
    }
    let (routing_token, routing_owner) = client.turn_state_with_auth_owner();
    state.async_compaction.idle_seed = Some(IdleSeed {
        snapshot: Arc::new(IdleSnapshot {
            history_version: state.history.history_version(),
            history_len: state.history.annotated_items().len(),
            window_id: state.auto_compact_window_ids().window_id.clone(),
            owner: witness.owner,
        }),
        step: Arc::clone(step),
        world_state: Arc::clone(world_state),
        deadline: witness.started + WARM_WINDOW,
        routing_token: (routing_owner == sess.services.model_client.auth_owner())
            .then_some(routing_token)
            .flatten(),
    });
}

#[tracing::instrument(skip_all)]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "idle registration is atomic with turn admission"
)]
pub(crate) async fn finish_turn(sess: &Arc<Session>, turn: &TurnContext, completed: bool) {
    if turn.config.idle_compaction_min_percent.is_none() {
        return;
    }
    let active = sess.active_turn.lock().await;
    let mut state = sess.state.lock().await;
    if state
        .async_compaction
        .idle_seed
        .as_ref()
        .is_none_or(|seed| seed.step.turn.sub_id != turn.sub_id)
    {
        return;
    }
    let Some(seed) = state.async_compaction.idle_seed.take() else {
        return;
    };
    let fire_at = Instant::now() + Duration::from_secs(turn.config.idle_compaction_delay_secs);
    if !completed
        || fire_at >= seed.deadline
        || active.is_some()
        || !seed.snapshot.matches(sess, &state)
        || state.last_started_turn_id.as_ref() != Some(&turn.sub_id)
    {
        return;
    }
    let compaction = &mut state.async_compaction;
    let cancellation = compaction.shutdown_cancellation.child_token();
    let (send, result) = oneshot::channel();
    compaction.idle = Some(IdleJob {
        snapshot: Arc::clone(&seed.snapshot),
        config: (
            turn.config.idle_compaction_min_percent,
            turn.config.idle_compaction_delay_secs,
        ),
        cancellation: cancellation.clone(),
        model: (
            seed.step.settings.model_info.slug.clone(),
            seed.step.settings.model_info.comp_hash.clone(),
        ),
        pending: Some(result),
        ready: None,
    });
    let session = Arc::downgrade(sess);
    let originator = AuthStorageOriginator::from_client_name(&turn.originator);
    compaction.tasks.spawn(originator.scope(async move {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => return,
            () = tokio::time::sleep_until(fire_at) => {}
        }
        let Some(sess) = session.upgrade() else {
            return;
        };
        run(&sess, seed, cancellation, send).await;
    }));
}

#[tracing::instrument(skip_all)]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "capture a stable idle snapshot under the turn admission lock"
)]
async fn run(
    sess: &Arc<Session>,
    seed: IdleSeed,
    cancellation: CancellationToken,
    send: oneshot::Sender<Box<BackgroundCompactionCandidate>>,
) {
    let step = &seed.step;
    let turn = &step.turn;
    if Instant::now() >= seed.deadline
        || sess.work_budget().is_exhausted()
        || sess.input_queue.has_pending_input(&sess.active_turn).await
    {
        return;
    }
    let base_instructions = sess.get_prompt_base_instructions().await;
    let (history, window) = {
        let active = sess.active_turn.lock().await;
        let state = sess.state.lock().await;
        if active.is_some()
            || !seed.snapshot.matches(sess, &state)
            || state.last_started_turn_id.as_ref() != Some(&turn.sub_id)
            || state.async_compaction.result.is_some()
            || cancellation.is_cancelled()
        {
            return;
        }
        (
            state.history.clone(),
            sess.current_window_from_state(&state),
        )
    };
    let prepared = capture_background_input(
        sess,
        step,
        history,
        base_instructions,
        seed.routing_token.clone(),
        seed.snapshot.owner.clone(),
        window,
    );
    let prepared = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return,
        () = tokio::time::sleep_until(seed.deadline) => return,
        prepared = prepared => prepared,
    };
    if Instant::now() >= seed.deadline || cancellation.is_cancelled() {
        return;
    }
    let request = run_background_compaction(
        sess,
        Arc::clone(step),
        Arc::clone(&seed.world_state),
        CompactionPhase::PostTurn,
        prepared,
        &cancellation,
        crate::compact_remote_v2::BackgroundCompactionAdmission::WhileIdle,
    );
    tokio::pin!(request);
    let result = tokio::select! {
        result = &mut request => result,
        () = tokio::time::sleep_until(seed.deadline) => {
            cancellation.cancel();
            let _ = request.await;
            return;
        }
    };
    match result {
        Ok(candidate) => {
            let _ = send.send(Box::new(candidate));
        }
        Err(error) => tracing::debug!(%error, "idle compaction did not produce a candidate"),
    }
}

#[tracing::instrument(skip_all)]
pub(in crate::session) async fn take_ready(
    sess: &Session,
    turn: &TurnContext,
) -> Option<Box<BackgroundCompactionCandidate>> {
    let mut state = sess.state.lock().await;
    let mut job = state.async_compaction.idle.take()?;
    let model = turn.capture_current_model_info();
    if job.model.0 != model.slug
        || job.model.1 != model.comp_hash
        || job.config
            != (
                turn.config.idle_compaction_min_percent,
                turn.config.idle_compaction_delay_secs,
            )
        || !job.snapshot.matches(sess, &state)
    {
        return None;
    }
    job.freeze();
    job.ready.take()
}
