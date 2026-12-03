use crate::GuardianReviewOutcome;
use crate::ReviewDeadline;
use crate::ReviewReport;
use crate::ReviewRequest;
use codex_analytics::GuardianReviewAnalyticsResult;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::SynchronousApprovalReviewer;
use codex_guardian_context::CachedApprovalContext;
use codex_protocol::approvals::GuardianReviewReason;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::ErrorEvent;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::GuardianAssessmentEvent;
use codex_protocol::protocol::ReviewDecision;
use std::future::Future;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tokio_util::sync::DropGuard;

/// Operations bound to one immutable action and its issuing context.
/// Hosts validate authority, publish supplied events and interrupt only the selected turn;
/// they do not select Guardian outcomes, retry policy or reporting effects.
/// Clones retain the same action and context. A cancelled attempt may keep its host and
/// prepared state alive under the parent's task tracker after approval returns.
pub trait ReviewHost: Clone + Send + Sync + 'static {
    type Prepared: Send + Sync + 'static;
    /// Evidence captured for one completed assessment, never reused by another attempt.
    type Evidence: Send + 'static;
    /// Returns the target's rules, or no evidence when they cannot be resolved.
    fn permissions(&self) -> Option<codex_guardian_context::PermissionContext>;
    /// Captures the turn currently servicing reviews, which may differ from a yielded cell's origin.
    fn servicing_turn(&self) -> impl Future<Output = Option<(String, Arc<ModelInfo>)>> + Send;
    /// Returns the owning turn and optional target item after validating the action.
    fn validate_action(&self) -> Result<(&str, Option<&str>), ReviewDecision>;
    /// Start a shadow and return a guard that cancels it if the live review is interrupted.
    fn start_shadow(
        &self,
        _approval_id: &str,
        _reason: GuardianReviewReason,
    ) -> Option<(DropGuard, crate::CohortSample)> {
        None
    }
    /// Prepares evidence and accounting, with a client event only for supported actions.
    fn prepare(
        &self,
        approval_id: &str,
        reason: GuardianReviewReason,
        deadline: ReviewDeadline,
        cancellation: &CancellationToken,
    ) -> impl Future<Output = Result<(Self::Prepared, ReviewReport), ReviewDecision>> + Send;
    /// Captures fresh authorization evidence and rejects stale approvals for each attempt.
    fn attempt(
        &self,
        prepared: &Self::Prepared,
        deadline: ReviewDeadline,
        cancellation: &CancellationToken,
    ) -> impl Future<
        Output = (
            GuardianReviewOutcome,
            GuardianReviewAnalyticsResult,
            Option<Self::Evidence>,
        ),
    > + Send;
    /// Returns current evidence only while the original action and history remain valid.
    fn cached_approval_context(
        &self,
        prepared: &Self::Prepared,
    ) -> impl Future<Output = Option<CachedApprovalContext>> + Send;
    fn emit(&self, event: EventMsg) -> impl Future<Output = ()> + Send;
    fn record_evidence(
        &self,
        prepared: &Self::Prepared,
        evidence: Self::Evidence,
        event: &GuardianAssessmentEvent,
    ) -> impl Future<Output = ()> + Send;
    fn interrupt(
        &self,
        turn_id: &str,
        warning: EventMsg,
        error: ErrorEvent,
    ) -> impl Future<Output = ()> + Send;
}

impl<H: ReviewHost> SynchronousApprovalReviewer for ReviewRequest<'_, H> {
    fn review<'a>(
        &'a self,
        _reason: GuardianReviewReason,
        _async_approval: Option<ExtensionFuture<'a, CachedApprovalContext>>,
    ) -> ExtensionFuture<'a, Option<ReviewDecision>> {
        Box::pin(async move {
            Some(if self.cancellation.is_cancelled() {
                ReviewDecision::Abort
            } else {
                ReviewDecision::denied("Guardian review is not supported in ASM")
            })
        })
    }
}
