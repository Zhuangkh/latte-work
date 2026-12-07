//! Minimal reviewed WebView2 boundary for browser page tools (find, capture and
//! the DOM-search fallback). Only `win32` may use unsafe; exported operations
//! take borrowed WebView2 interfaces and return owned data.
#![deny(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

mod find_session;
pub use find_session::{FindRequest, FindSession};

#[cfg(windows)]
#[allow(unsafe_code)]
mod win32;

#[cfg(windows)]
pub use win32::{
    CookieKey, FindOutcome, browser_shortcut_listener, capture, cookies, devtools, document,
    execute_script, find, matches_domain, remove_security_listener, security_listener, stop_find,
};

/// Maps a Windows virtual-key press with modifier state to a built-in browser
/// shortcut action. Ignores AltGr (`ctrl && alt`) and unrelated combinations.
pub fn browser_shortcut_action(
    virtual_key: u32,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> Option<&'static str> {
    if !ctrl || alt {
        return None;
    }
    match virtual_key {
        0x46 if !shift => Some("find"),
        0x50 if !shift => Some("print"),
        0x59 if !shift => Some("history"),
        0xBB | 0x6B => Some("zoom-in"),
        0xBD | 0x6D => Some("zoom-out"),
        0x30 | 0x60 if !shift => Some("zoom-reset"),
        _ => None,
    }
}

#[cfg(test)]
mod shortcut_tests {
    use super::browser_shortcut_action;

    #[test]
    fn maps_ctrl_browser_shortcuts_and_ignores_altgr_and_shifted_letters() {
        assert_eq!(
            browser_shortcut_action(0x46, true, false, false),
            Some("find")
        );
        assert_eq!(
            browser_shortcut_action(0x50, true, false, false),
            Some("print")
        );
        assert_eq!(
            browser_shortcut_action(0x59, true, false, false),
            Some("history")
        );
        assert_eq!(
            browser_shortcut_action(0xBB, true, false, false),
            Some("zoom-in")
        );
        assert_eq!(
            browser_shortcut_action(0xBB, true, false, true),
            Some("zoom-in")
        );
        assert_eq!(
            browser_shortcut_action(0x6B, true, false, false),
            Some("zoom-in")
        );
        assert_eq!(
            browser_shortcut_action(0xBD, true, false, false),
            Some("zoom-out")
        );
        assert_eq!(
            browser_shortcut_action(0x6D, true, false, false),
            Some("zoom-out")
        );
        assert_eq!(
            browser_shortcut_action(0x30, true, false, false),
            Some("zoom-reset")
        );
        assert_eq!(
            browser_shortcut_action(0x60, true, false, false),
            Some("zoom-reset")
        );
        // AltGr sets both Ctrl and Alt on Windows; never hijack it.
        assert_eq!(browser_shortcut_action(0x46, true, true, false), None);
        assert_eq!(browser_shortcut_action(0x46, false, false, false), None);
        assert_eq!(browser_shortcut_action(0x46, true, false, true), None);
        assert_eq!(browser_shortcut_action(0x50, true, false, true), None);
        assert_eq!(browser_shortcut_action(0x59, true, false, true), None);
        assert_eq!(browser_shortcut_action(0x30, true, false, true), None);
    }
}
