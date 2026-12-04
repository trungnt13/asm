#![cfg(test)]

use super::wayland_primary_available;
use std::ffi::OsStr;

#[test]
fn wayland_fallback_requires_the_compositors_own_x11_listener() {
    let available = |probe, display: Option<&str>| {
        wayland_primary_available(probe, display.map(OsStr::new), |number| number == 0)
    };
    assert!(available(true, None));
    assert!(available(false, Some(":0.0")));
    assert!(!available(false, Some(":99")));
    assert!(!available(false, None));
    assert!(!available(false, Some("localhost:0")));
    assert!(!available(true, Some("localhost:0")));
}
