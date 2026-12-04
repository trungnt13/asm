use std::time::Instant;

use codex_analytics::GuardianReviewAnalyticsResult;
use codex_otel::SessionTelemetry;
use codex_protocol::openai_models::GuardianScope;
use codex_protocol::protocol::ReviewDecision;

use crate::GuardianReviewOutcome;
use crate::ReviewDeadline;

pub struct CohortSample;

impl CohortSample {
    pub fn start(
        _telemetry: &SessionTelemetry,
        _category: GuardianScope,
        _started: Instant,
    ) -> [Self; 2] {
        [Self, Self]
    }

    pub fn skipped(_telemetry: &SessionTelemetry, _category: GuardianScope, _reason: &'static str) {
    }

    pub fn preparation_failed(self, _decision: &ReviewDecision, _deadline: ReviewDeadline) {}

    pub fn finish(
        self,
        _result: &GuardianReviewOutcome,
        _analytics: &GuardianReviewAnalyticsResult,
    ) {
    }
}
