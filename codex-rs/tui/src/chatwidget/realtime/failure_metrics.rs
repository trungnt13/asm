//! Bounded failure classification for locally owned voice sessions.
//! Each session records at most one cause, while lifecycle phase remains an independent fact.

use super::RealtimeConversationPhase;
use crate::chatwidget::ChatWidget;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RealtimeFailureCause {
    AppServerDisconnect,
    AppServerRequest,
    Backend,
    LocalRequest,
    SpeechDelivery,
    TransportClosed,
    UnknownClose,
}

impl RealtimeFailureCause {
    fn as_str(self) -> &'static str {
        match self {
            Self::AppServerDisconnect => "app_server_disconnect",
            Self::AppServerRequest => "app_server_request",
            Self::Backend => "backend",
            Self::LocalRequest => "local_request",
            Self::SpeechDelivery => "speech_delivery",
            Self::TransportClosed => "transport_closed",
            Self::UnknownClose => "unknown_close",
        }
    }
}

impl ChatWidget {
    pub(crate) fn record_realtime_failure(&mut self, cause: RealtimeFailureCause) {
        if self.realtime_conversation.phase == RealtimeConversationPhase::Inactive
            || self.realtime_conversation.failure_recorded
        {
            return;
        }
        self.realtime_conversation.failure_recorded = true;
        let phase = match self.realtime_conversation.phase {
            RealtimeConversationPhase::Inactive => "inactive",
            RealtimeConversationPhase::Starting => "starting",
            RealtimeConversationPhase::Active => "active",
            RealtimeConversationPhase::Stopping => "stopping",
        };
        self.session_telemetry.counter(
            "codex.voice.session.failure",
            /*inc*/ 1,
            &[("cause", cause.as_str()), ("phase", phase)],
        );
    }
}
