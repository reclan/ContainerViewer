//! Winit delivers raw modifiers before Slint maps Command to Control on macOS.
use slint::winit_030::winit::keyboard::ModifiersState;

#[derive(Clone, Copy)]
pub(super) enum ShortcutProvider {
    Control,
    Command,
}

pub(super) fn provider() -> ShortcutProvider {
    if cfg!(target_os = "macos") {
        ShortcutProvider::Command
    } else {
        ShortcutProvider::Control
    }
}

impl ShortcutProvider {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Control => "Ctrl",
            Self::Command => "Cmd",
        }
    }

    pub(super) fn active(self, state: ModifiersState) -> bool {
        // Shift is needed for '+' on many layouts.
        let primary = match self {
            Self::Control => ModifiersState::CONTROL,
            Self::Command => ModifiersState::SUPER,
        };
        state - ModifiersState::SHIFT == primary
    }

    pub(super) fn closes_window(self, state: ModifiersState, key: &str) -> bool {
        // The default app menu handles Cmd+Q, but has no Close Window item.
        matches!(self, Self::Command)
            && state == ModifiersState::SUPER
            && key.eq_ignore_ascii_case("w")
    }
}

#[cfg(test)]
mod tests {
    use super::{ModifiersState as M, ShortcutProvider::*};

    #[test]
    fn raw_zoom_modifiers_match_slints_shortcuts() {
        for (provider, primary, other) in [
            (Command, M::SUPER, M::CONTROL),
            (Control, M::CONTROL, M::SUPER),
        ] {
            assert!(provider.active(primary));
            assert!(provider.active(primary | M::SHIFT));
            assert!(!provider.active(other));
            assert!(!provider.active(primary | other));
            assert!(!provider.active(primary | M::ALT));
            assert!(!provider.active(M::empty()));
        }
    }

    #[test]
    fn only_command_w_closes_the_window() {
        assert!(Command.closes_window(M::SUPER, "w"));
        assert!(!Command.closes_window(M::SUPER | M::SHIFT, "w"));
        assert!(!Command.closes_window(M::SUPER, "q"));
        assert!(!Control.closes_window(M::CONTROL, "w"));
        assert!(!Control.closes_window(M::SUPER, "w"));
    }
}
