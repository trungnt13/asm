use codex_protocol::error::CodexErr;
use codex_protocol::error::Result;
use std::sync::OnceLock;

/// Budget reminder returned by a custom controller and acknowledged after history insertion.
pub struct RolloutBudgetReminder {
    pub remaining_units: f64,
    /// Backend-defined reminder position, returned unchanged on acknowledgement.
    pub reminder_index: i64,
}

/// Admission gate shared by agents when their accounting owner stops new work.
#[derive(Debug, Default)]
pub(crate) struct RolloutWorkGate(OnceLock<()>);

impl RolloutWorkGate {
    pub(crate) fn stop_new_work(&self) {
        let _ = self.0.set(());
    }

    pub(crate) fn is_exhausted(&self) -> bool {
        self.0.get().is_some()
    }

    pub(crate) fn check_start(&self) -> Result<()> {
        if self.is_exhausted() {
            return Err(CodexErr::SessionBudgetExceeded);
        }
        Ok(())
    }
}
