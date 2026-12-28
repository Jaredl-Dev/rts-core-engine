//! The player's pointer: when it's held inside the window (the Options screen's two Lock ... Cursor To Window rows).

/// Whether the system can hold the cursor in a window (winit: macOS can only lock it in place).
pub const CAN_HOLD: bool = cfg!(not(target_os = "macos"));

/// When the cursor is held in the window, in one window mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LockWhen {
    Off,
    /// During a match or a replay.
    #[default]
    InGame,
    /// In the menus and lobbies too.
    Always,
}

impl LockWhen {
    /// The option's value, as its console command carries it: 0, 1 or 2.
    pub fn from_console(value: &str) -> Option<Self> {
        match value {
            "0" => Some(Self::Off),
            "1" => Some(Self::InGame),
            "2" => Some(Self::Always),
            _ => None,
        }
    }
}

/// The player's choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PointerOptions {
    pub lock_fullscreen: LockWhen,
    pub lock_windowed: LockWhen,
}

/// What the window is doing.
#[derive(Clone, Copy, Debug)]
pub struct WindowState {
    pub fullscreen: bool,
    /// A match or a replay, its interface up.
    pub in_game: bool,
    pub focused: bool,
    /// The pointer has been over the window since it got the focus: holding it never pulls it in.
    pub pointer_inside: bool,
    /// A pop-up that takes all input (`AddInputCapture`).
    pub modal: bool,
    /// The player must be able to reach it.
    pub second_window: bool,
    /// A screenshot, benchmark or `--ticks` run: nobody is at the mouse.
    pub unattended: bool,
}

impl PointerOptions {
    /// Is the cursor to be held in the window?
    pub fn holds(&self, window: &WindowState) -> bool {
        let when = if window.fullscreen { self.lock_fullscreen } else { self.lock_windowed };
        window.has_player()
            && match when {
                LockWhen::Off => false,
                LockWhen::InGame => window.in_game,
                LockWhen::Always => true,
            }
    }
}

impl WindowState {
    /// Is the player at this window with the mouse, nothing in the way?
    fn has_player(&self) -> bool {
        self.focused && self.pointer_inside && !self.modal && !self.second_window && !self.unattended
    }
}

/// Is `at` on a window `size`?
pub fn inside((x, y): (f64, f64), (width, height): (u32, u32)) -> bool {
    (0.0..f64::from(width)).contains(&x) && (0.0..f64::from(height)).contains(&y)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A focused fullscreen game with the pointer over it.
    const PLAYING: WindowState = WindowState { fullscreen: true, in_game: true, focused: true, pointer_inside: true, modal: false, second_window: false, unattended: false };

    #[test]
    fn the_cursor_is_held_only_while_its_option_and_the_window_allow() {
        let options = PointerOptions::default();
        let windowed = WindowState { fullscreen: false, ..PLAYING };
        assert!(options.holds(&PLAYING));
        assert!(options.holds(&windowed));
        for free in [
            WindowState { in_game: false, ..PLAYING },
            WindowState { focused: false, ..PLAYING },
            WindowState { pointer_inside: false, ..PLAYING },
            WindowState { modal: true, ..PLAYING },
            WindowState { second_window: true, ..PLAYING },
            WindowState { unattended: true, ..PLAYING },
        ] {
            assert!(!options.holds(&free), "{free:?}");
        }
        let chosen = PointerOptions { lock_fullscreen: LockWhen::Always, lock_windowed: LockWhen::Off };
        assert!(chosen.holds(&WindowState { in_game: false, ..PLAYING }));
        assert!(!chosen.holds(&windowed));
    }

}
