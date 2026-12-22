//! Physical bindings and their static labels. GPUI's secondary modifier is
//! Command on macOS and Control on Linux. Keep PTY control bytes independent.
use gpui::Modifiers;
use std::borrow::Cow;

macro_rules! hotkey {
    (primary, $key:literal) => {
        hotkey!("⌘", "Ctrl+", $key)
    };
    (shift, $key:literal) => {
        hotkey!("⌘⇧", "Ctrl+Shift+", $key)
    };
    (alt, $key:literal) => {
        hotkey!("⌘⌥", "Ctrl+Alt+", $key)
    };
    (control, $key:literal) => {
        hotkey!("⌃", "Ctrl+", $key)
    };
    (macro_key, $key:literal) => {
        hotkey!("⌃⇧", "Ctrl+Alt+", $key)
    };
    (option, $key:literal) => {
        hotkey!("⌥", "Alt+", $key)
    };
    ($mac:literal, $linux:literal, $key:literal) => {
        if cfg!(target_os = "linux") {
            concat!($linux, $key)
        } else {
            concat!($mac, $key)
        }
    };
}

pub(crate) fn primary(modifiers: &Modifiers) -> bool {
    if cfg!(target_os = "linux") {
        modifiers.control
    } else {
        modifiers.platform
    }
}

/// Controllers use stable action names even when the physical binding differs.
pub(crate) fn binding(key: &str) -> Cow<'_, str> {
    if cfg!(target_os = "linux")
        && let Some(suffix) = key.strip_prefix("cmd-")
    {
        return Cow::Owned(format!("ctrl-{suffix}"));
    }
    Cow::Borrowed(key)
}

#[cfg(target_os = "linux")]
mod native {
    // Plain Ctrl+Backspace belongs to the text field in a dialog.
    pub(crate) const REMOVE: &str = "ctrl-shift-backspace";
    pub(crate) const QUIT: &str = "ctrl-shift-q";
    pub(crate) const RECORD: &str = "ctrl-alt-r";
    pub(crate) const PLAY: &str = "ctrl-alt-p";
    pub(crate) const TERMINAL_COPY: &str = "ctrl-shift-c";
    pub(crate) const TERMINAL_PASTE: &str = "ctrl-shift-v";
    pub(crate) const TERMINAL_CLOSE: &str = "ctrl-shift-w";
}

#[cfg(target_os = "macos")]
mod native {
    pub(crate) const REMOVE: &str = "cmd-backspace";
    pub(crate) const QUIT: &str = "cmd-q";
    pub(crate) const RECORD: &str = "ctrl-shift-r";
    pub(crate) const PLAY: &str = "ctrl-shift-p";
    pub(crate) const TERMINAL_COPY: &str = "cmd-c";
    pub(crate) const TERMINAL_PASTE: &str = "cmd-v";
    pub(crate) const TERMINAL_CLOSE: &str = "cmd-w";
}
pub(crate) use native::*;

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Keystroke;

    #[test]
    fn primary_keys_and_terminal_shortcuts_do_not_steal_control_bytes() {
        let parse = |s: &str| Keystroke::parse(s).unwrap();
        assert_eq!(parse("secondary-s"), parse(&binding("cmd-s")));
        assert!(primary(&parse("secondary-i").modifiers));
        for (binding, reserved) in [
            (REMOVE, "ctrl-backspace"),
            (QUIT, "ctrl-q"),
            (TERMINAL_COPY, "ctrl-c"),
            (TERMINAL_PASTE, "ctrl-v"),
            (TERMINAL_CLOSE, "ctrl-w"),
            (RECORD, "secondary-shift-r"),
            (PLAY, "secondary-shift-p"),
        ] {
            assert_ne!(parse(binding), parse(reserved));
        }
    }
}
