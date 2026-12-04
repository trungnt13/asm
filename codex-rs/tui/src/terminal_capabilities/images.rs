//! Detects image protocols and placement support, including fullscreen-only virtual placements.
use crate::tui::fullscreen_virtual_image_base;
use codex_terminal_detection::Multiplexer;
use codex_terminal_detection::TerminalInfo;
use codex_terminal_detection::TerminalName;
use codex_terminal_detection::terminal_info;
use std::env;

/// Some implementations discard pixel data when the placement is removed.
pub(crate) fn retains_image_data() -> bool {
    terminal_info().name != TerminalName::Iterm2
}

impl ImageProtocol {
    /// File-backed placements and Sixel pixels can scroll with inserted history.
    pub(crate) fn survives_history_insertion(self) -> bool {
        self == Self::Kitty
    }
}

const ITERM2_KITTY_MIN_VERSION: (u64, u64, u64) = (3, 6, 0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageProtocol {
    Kitty,
    KittyLocalFile,
    Sixel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageSupport {
    Supported(ImageProtocol),
    Unsupported(UnsupportedImageReason),
}

impl ImageSupport {
    pub(crate) fn protocol(self) -> Option<ImageProtocol> {
        match self {
            Self::Supported(protocol) => Some(protocol),
            Self::Unsupported(UnsupportedImageReason::RequiresVirtualPlacement) => {
                fullscreen_virtual_image_base().map(|_| ImageProtocol::Kitty)
            }
            Self::Unsupported(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnsupportedImageReason {
    RequiresVirtualPlacement,
    UnsafePanePlacement,
    UpgradeRequired,
    Terminal,
}

pub(crate) fn detect_image_support() -> ImageSupport {
    if super::is_tmux_session() {
        return ImageSupport::Unsupported(UnsupportedImageReason::RequiresVirtualPlacement);
    }

    if super::zellij_session() {
        return ImageSupport::Unsupported(UnsupportedImageReason::UnsafePanePlacement);
    }

    image_support_for_terminal_environment(&terminal_info())
}

pub(crate) fn wrap_graphics_command(command: &str) -> String {
    if !super::tmux_transport() {
        return command.to_string();
    }

    super::escaped_dcs(command)
}

fn image_support_for_terminal_environment(info: &TerminalInfo) -> ImageSupport {
    if info.name == TerminalName::Orca {
        return if supports_orca_kitty_graphics(
            info,
            env::var("ORCA_IMAGE_PROTOCOL").ok().as_deref(),
            env::var("TERM").ok().as_deref(),
            /*sty_present*/ super::screen_active(),
        ) {
            ImageSupport::Supported(ImageProtocol::Kitty)
        } else {
            ImageSupport::Unsupported(UnsupportedImageReason::Terminal)
        };
    }

    if env::var_os("KITTY_WINDOW_ID").is_some() {
        return ImageSupport::Supported(ImageProtocol::Kitty);
    }

    if env::var_os("WEZTERM_EXECUTABLE").is_some() || env::var_os("WEZTERM_VERSION").is_some() {
        return ImageSupport::Supported(ImageProtocol::Kitty);
    }

    image_support_for_terminal(info)
}

fn supports_orca_kitty_graphics(
    info: &TerminalInfo,
    protocol: Option<&str>,
    term: Option<&str>,
    sty_present: bool,
) -> bool {
    info.multiplexer.is_none()
        && protocol == Some("kitty")
        && !sty_present
        && !term.is_some_and(|term| {
            term == "dumb" || term.starts_with("screen") || term.starts_with("tmux")
        })
}

fn image_support_for_terminal(info: &TerminalInfo) -> ImageSupport {
    match info.multiplexer {
        Some(Multiplexer::Tmux { .. }) => {
            return ImageSupport::Unsupported(UnsupportedImageReason::RequiresVirtualPlacement);
        }
        Some(Multiplexer::Zellij { .. }) => {
            return ImageSupport::Unsupported(UnsupportedImageReason::UnsafePanePlacement);
        }
        None => {}
    }

    if supports_iterm2_kitty_graphics(info) {
        return ImageSupport::Supported(ImageProtocol::KittyLocalFile);
    }

    if is_iterm2_terminal(info) {
        return ImageSupport::Unsupported(UnsupportedImageReason::UpgradeRequired);
    }

    if supports_kitty_graphics(info) {
        return ImageSupport::Supported(ImageProtocol::Kitty);
    }

    if supports_sixel(info) {
        return ImageSupport::Supported(ImageProtocol::Sixel);
    }

    ImageSupport::Unsupported(UnsupportedImageReason::Terminal)
}

fn supports_iterm2_kitty_graphics(info: &TerminalInfo) -> bool {
    is_iterm2_terminal(info)
        && version_is_at_least(
            info.version.as_deref(),
            /*minimum*/ ITERM2_KITTY_MIN_VERSION,
        )
}

fn is_iterm2_terminal(info: &TerminalInfo) -> bool {
    matches!(info.name, TerminalName::Iterm2)
        || terminal_field_contains(info.term_program.as_deref(), "iterm")
}

fn supports_kitty_graphics(info: &TerminalInfo) -> bool {
    matches!(
        info.name,
        TerminalName::Ghostty | TerminalName::Kitty | TerminalName::Rex | TerminalName::WezTerm
    ) || terminal_field_contains(info.term.as_deref(), "kitty")
        || terminal_field_contains(info.term.as_deref(), "ghostty")
        || terminal_field_contains(info.term.as_deref(), "wezterm")
        || terminal_field_contains(info.term_program.as_deref(), "kitty")
        || terminal_field_contains(info.term_program.as_deref(), "ghostty")
        || terminal_field_contains(info.term_program.as_deref(), "wezterm")
}

fn supports_sixel(info: &TerminalInfo) -> bool {
    matches!(info.name, TerminalName::WindowsTerminal)
        || terminal_field_contains(info.term.as_deref(), "sixel")
        || terminal_field_contains(info.term.as_deref(), "mlterm")
        || terminal_field_contains(info.term.as_deref(), "foot")
}

fn terminal_field_contains(value: Option<&str>, needle: &str) -> bool {
    value.is_some_and(|value| value.to_ascii_lowercase().contains(needle))
}

fn version_is_at_least(version: Option<&str>, minimum: (u64, u64, u64)) -> bool {
    parse_dotted_version(version).is_some_and(|version| version >= minimum)
}

fn parse_dotted_version(version: Option<&str>) -> Option<(u64, u64, u64)> {
    let version = version?;
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;

    if parts.next().is_some() {
        return None;
    }

    Some((major, minor, patch))
}

#[cfg(test)]
#[path = "images_tests.rs"]
pub(crate) mod tests;
