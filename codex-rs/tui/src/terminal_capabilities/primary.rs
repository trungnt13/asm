//! Detect local Linux PRIMARY without consuming an inherited Wayland socket.

use super::PasteOwner;
use codex_utils_path::linux_system_executable;
use nix::sys::socket::AddressFamily;
use nix::sys::socket::SockFlag;
use nix::sys::socket::SockType;
use nix::sys::socket::UnixAddr;
use nix::sys::socket::connect;
use nix::sys::socket::getsockopt;
use nix::sys::socket::socket;
use nix::sys::socket::sockopt::PeerCredentials;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

pub(crate) fn detect_primary_selection() -> Arc<AtomicBool> {
    if !local_primary_session() {
        return Default::default();
    }
    let display = std::env::var_os("DISPLAY");
    let Some(wayland) = std::env::var_os("WAYLAND_DISPLAY") else {
        return Arc::new(AtomicBool::new(x11_primary_available()));
    };

    let available = Arc::new(AtomicBool::new(false));
    let result = Arc::clone(&available);
    let _ = std::thread::Builder::new().spawn(move || {
        let supported = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .is_ok_and(|runtime| {
                runtime.block_on(crate::clipboard_copy::linux::wayland_primary_supported())
            });
        let supported = wayland_primary_available(supported, display.as_deref(), |number| {
            x11_helper_installed() && same_listener(PathBuf::from(wayland), number).unwrap_or(false)
        });
        result.store(supported, Ordering::Relaxed);
    });
    available
}

pub(crate) fn local_primary_session() -> bool {
    !super::is_ssh_session()
        && !super::is_tmux_session()
        && !super::is_wsl_session()
        && !matches!(super::paste_owner(), PasteOwner::Terminal(_))
        && std::env::var_os("WAYLAND_SOCKET").is_none()
}

pub(crate) fn x11_primary_available() -> bool {
    let Some(number) = std::env::var_os("DISPLAY")
        .as_deref()
        .and_then(local_x11_display)
    else {
        return false;
    };
    x11_helper_installed()
        && std::env::var_os("WAYLAND_DISPLAY")
            .is_none_or(|wayland| same_listener(PathBuf::from(wayland), number).unwrap_or(false))
}

fn x11_helper_installed() -> bool {
    ["xclip", "xsel"]
        .into_iter()
        .any(|helper| linux_system_executable(helper).is_some())
}

fn wayland_primary_available(
    supported: bool,
    display: Option<&std::ffi::OsStr>,
    same_session: impl FnOnce(u16) -> bool,
) -> bool {
    let number = display.and_then(local_x11_display);
    if supported {
        display.is_none() || number.is_some()
    } else {
        number.is_some_and(same_session)
    }
}

fn local_x11_display(display: &std::ffi::OsStr) -> Option<u16> {
    let (host, suffix) = display.to_str()?.rsplit_once(':')?;
    if !matches!(host, "" | "unix/") {
        return None;
    }
    suffix.split('.').next()?.parse().ok()
}

// Mutter opens both listeners and passes the X11 sockets to XWayland. Linux
// reports the listener's credentials even after the file descriptor is passed.
fn same_listener(mut wayland: PathBuf, number: u16) -> Option<bool> {
    if !wayland.is_absolute() {
        wayland = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(wayland);
    }
    let peer = |address: &UnixAddr| {
        let fd = socket(
            AddressFamily::Unix,
            SockType::Stream,
            SockFlag::SOCK_NONBLOCK | SockFlag::SOCK_CLOEXEC,
            /*protocol*/ None,
        )
        .ok()?;
        connect(fd.as_raw_fd(), address).ok()?;
        getsockopt(&fd, PeerCredentials).ok()
    };
    let owner = peer(&UnixAddr::new(&wayland).ok()?)?;
    let path = format!("/tmp/.X11-unix/X{number}");
    // Match X11 clients' preference for the abstract socket.
    let x11 = peer(&UnixAddr::new_abstract(path.as_bytes()).ok()?)
        .or_else(|| peer(&UnixAddr::new(path.as_str()).ok()?))?;
    Some(owner.pid() > 0 && owner == x11)
}

#[cfg(test)]
#[path = "primary_tests.rs"]
mod tests;
