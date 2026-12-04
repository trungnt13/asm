//! Realtime UI state, speaker interruption, and footer controls.

use super::*;

impl ChatWidget {
    pub(crate) fn toggle_realtime_microphone(&mut self) {
        self.show_voice_unavailable();
    }

    pub(crate) fn realtime_microphone_shortcut_available(&self) -> bool {
        self.realtime_conversation.phase == RealtimeConversationPhase::Active
            && self.realtime_conversation.thread_id.is_some()
            && self.realtime_conversation.thread_id == self.thread_id()
            && self.bottom_pane.no_modal_or_popup_active()
    }

    pub(in crate::chatwidget) fn realtime_microphone_is_listening(&self) -> bool {
        !self.realtime_conversation.microphone_muted
            && self.realtime_conversation.thread_id.is_some()
            && self.realtime_conversation.thread_id == self.thread_id()
            && match self.realtime_conversation.phase {
                RealtimeConversationPhase::Active => true,
                RealtimeConversationPhase::Inactive
                | RealtimeConversationPhase::Starting
                | RealtimeConversationPhase::Stopping => false,
            }
    }

    pub(super) fn release_realtime_speaker(&mut self) {
        let acknowledged = self
            .realtime_conversation
            .interruption_acknowledged_until
            .take()
            .is_some();
        self.realtime_conversation.speaker_suppression_generation = None;
        if acknowledged {
            self.update_realtime_footer();
        }
    }

    pub(super) fn suppress_active_realtime_speaker(&mut self) {
        // Quiet turns must not wait for captions before accepting their first
        // audio packets. Only interrupt output that may belong to an older turn.
        if self
            .realtime_conversation
            .assistant_transcript_generation
            .is_some()
            || self
                .realtime_conversation
                .pending_speech
                .iter()
                .any(|pending| {
                    pending.input_generation != self.realtime_conversation.input_generation
                        && !pending.captioned
                        && matches!(
                            pending.state,
                            PendingSpeechState::Queued(_) | PendingSpeechState::Accepted
                        )
                })
            || self.realtime_conversation.speaker_level > 0
            || self
                .realtime_conversation
                .speaker_active_until
                .is_some_and(|deadline| deadline > Instant::now())
            || self
                .realtime_conversation
                .speaker_suppression_generation
                .is_some()
        {
            self.suppress_realtime_speaker();
        }
    }

    pub(super) fn suppress_realtime_speaker(&mut self) {
        self.realtime_conversation.speaker_suppression_generation =
            Some(self.realtime_conversation.input_generation);
        self.realtime_conversation.speaker_level = 0;
        for (_, speaker) in &mut self.realtime_conversation.audio_meter_history {
            *speaker = 0;
        }
        self.realtime_conversation.speaker_active_until = None;
        self.update_realtime_footer();
    }

    pub(super) fn resume_realtime_speaker_for(&mut self, role: &str, text: &str) {
        if role == "assistant"
            && !text.trim().is_empty()
            && self.realtime_conversation.assistant_transcript_generation
                == Some(self.realtime_conversation.input_generation)
            && self.realtime_conversation.latest_input_was_voice
            && self.realtime_conversation.speaker_suppression_generation
                == Some(self.realtime_conversation.input_generation)
        {
            self.release_realtime_speaker();
        }
    }

    pub(in crate::chatwidget) fn update_realtime_footer(&mut self) {
        let microphone_live = self.realtime_microphone_is_listening();
        let active = self.realtime_conversation.phase == RealtimeConversationPhase::Active;
        if !matches!(
            self.realtime_conversation.phase,
            RealtimeConversationPhase::Starting | RealtimeConversationPhase::Active
        ) || self.realtime_conversation.thread_id != self.thread_id()
        {
            self.bottom_pane.set_voice_strip(/*state*/ None);
            return;
        }

        let activity = if self.realtime_conversation.phase == RealtimeConversationPhase::Starting {
            "connecting"
        } else if self.realtime_conversation.microphone_muted {
            "muted"
        } else if self
            .realtime_conversation
            .interruption_acknowledged_until
            .is_some_and(|deadline| deadline > Instant::now())
        {
            "heard"
        } else if self.realtime_conversation.speaker_level > 0
            || self
                .realtime_conversation
                .speaker_active_until
                .is_some_and(|deadline| deadline > Instant::now())
        {
            "speaking"
        } else {
            "listening"
        };
        self.bottom_pane.set_voice_strip(Some(VoiceStripState {
            mute_hint: self.chat_keymap.voice_mute_hint(),
            phase: if active {
                VoiceStripPhase::Active
            } else {
                VoiceStripPhase::Connecting
            },
            microphone_live,
            microphone_muted: self.realtime_conversation.microphone_muted,
            microphone_history: self
                .realtime_conversation
                .audio_meter_history
                .iter()
                .map(|(microphone, _)| *microphone)
                .collect(),
            speaker_history: self
                .realtime_conversation
                .audio_meter_history
                .iter()
                .map(|(_, speaker)| *speaker)
                .collect(),
            activity,
            animations: self.local_settings.tui.animations,
            progress: self.local_settings.tui.effects.progress,
        }));
    }
}
