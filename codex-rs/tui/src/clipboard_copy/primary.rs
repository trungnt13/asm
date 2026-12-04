//! Local Linux PRIMARY selection. Never forward PRIMARY over SSH, tmux, or WSL.

use super::worker::CopySetup;
#[cfg(target_os = "linux")]
use super::worker::PasteSource;
use std::time::Instant;

#[cfg(target_os = "linux")]
pub(super) fn copy(text: &str, setup: &CopySetup) -> Result<(), String> {
    setup.begin_delivery()?;
    super::linux::copy(text, PasteSource::Primary, &setup.cancel)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn copy(_text: &str, _setup: &CopySetup) -> Result<(), String> {
    Err("X11 primary selection unavailable".into())
}

#[cfg(target_os = "linux")]
pub(super) fn read(deadline: Instant) -> Result<String, String> {
    let text = super::linux::read_text(PasteSource::Primary, deadline)?;
    crate::clipboard_paste::text::validate(text, deadline)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn read(_deadline: Instant) -> Result<String, String> {
    Err("X11 primary selection unavailable".into())
}
