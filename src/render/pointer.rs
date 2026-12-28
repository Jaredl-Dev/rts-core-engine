//! The player's pointer: when it's held inside the window (the Options screen's two Lock ... Cursor To Window rows), and
//! how it pans the view from the window's edges (Screen Edge Pans Main View).
//!
//! The original pans from the outermost pixel, in fullscreen only, whether or not the cursor is locked (the world view's
//! frame, SupremeCommander.exe 0x876d20). This engine differs on purpose: a 3-pixel edge (logical), in a window too, and
//! only while the cursor is held where the system can hold it.

use super::console::console_bool;

/// The edge that pans, in logical pixels.
pub const EDGE_ZONE: f32 = 3.0;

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

/// Screen Edge Pans Main View.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EdgePan {
    Off,
    #[default]
    FullscreenAndWindowed,
    Fullscreen,
}

impl EdgePan {
    /// `ui_ScreenEdgeScrollView`'s value: the original's off and on (0, 1), and 2 for fullscreen only.
    pub fn from_console(value: &str) -> Option<Self> {
        if value == "2" {
            return Some(Self::Fullscreen);
        }
        console_bool(value).map(|on| if on { Self::FullscreenAndWindowed } else { Self::Off })
    }
}

/// The player's choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PointerOptions {
    pub lock_fullscreen: LockWhen,
    pub lock_windowed: LockWhen,
    pub edge_pan: EdgePan,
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

    /// May the window's edges pan the view? `can_hold`: whether this system can hold the cursor at all
    /// ([`CAN_HOLD`]); where it can, they pan only while it's held.
    pub fn edges_pan(&self, window: &WindowState, can_hold: bool) -> bool {
        let allowed = match self.edge_pan {
            EdgePan::Off => false,
            EdgePan::FullscreenAndWindowed => true,
            EdgePan::Fullscreen => window.fullscreen,
        };
        allowed && window.in_game && window.has_player() && (!can_hold || self.holds(window))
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

/// The pan (right, down: each -1, 0 or 1) the pointer at `at` asks for, `zone` pixels in from the edges of a window
/// `size`.
pub fn edge_direction((x, y): (f64, f64), size: (u32, u32), zone: f64) -> (f32, f32) {
    if !inside((x, y), size) {
        return (0.0, 0.0);
    }
    let (w, h) = (f64::from(size.0), f64::from(size.1));
    let axis = |at: f64, length: f64| f32::from(i8::from(at >= length - zone) - i8::from(at < zone));
    (axis(x, w), axis(y, h))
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
        let chosen = PointerOptions { lock_fullscreen: LockWhen::Always, lock_windowed: LockWhen::Off, ..options };
        assert!(chosen.holds(&WindowState { in_game: false, ..PLAYING }));
        assert!(!chosen.holds(&windowed));

        // The edges pan only while the cursor is held, except where nothing can hold it.
        assert!(options.edges_pan(&PLAYING, true));
        assert!(!chosen.edges_pan(&windowed, true));
        assert!(chosen.edges_pan(&windowed, false));
        assert!(!options.edges_pan(&WindowState { modal: true, ..PLAYING }, false));
        assert!(!options.edges_pan(&WindowState { focused: false, ..PLAYING }, false));
        let fullscreen_only = PointerOptions { edge_pan: EdgePan::Fullscreen, ..options };
        assert!(fullscreen_only.edges_pan(&PLAYING, true));
        assert!(!fullscreen_only.edges_pan(&windowed, true));
        assert!(!PointerOptions { edge_pan: EdgePan::Off, ..options }.edges_pan(&PLAYING, true));
    }

    #[test]
    fn the_window_edges_pan_their_way_and_corners_both() {
        let size = (1920, 1080);
        let at = |x, y| edge_direction((x, y), size, 3.0);
        assert_eq!(at(0.0, 540.0), (-1.0, 0.0));
        assert_eq!(at(1919.0, 540.0), (1.0, 0.0));
        assert_eq!(at(960.0, 0.0), (0.0, -1.0));
        assert_eq!(at(960.0, 1079.0), (0.0, 1.0));
        assert_eq!(at(0.0, 0.0), (-1.0, -1.0));
        assert_eq!(at(1919.0, 1079.0), (1.0, 1.0));
        // Where the zone ends.
        assert_eq!(at(2.9, 540.0), (-1.0, 0.0));
        assert_eq!(at(3.0, 540.0), (0.0, 0.0));
        assert_eq!(at(1916.9, 540.0), (0.0, 0.0));
        assert_eq!(at(1917.0, 540.0), (1.0, 0.0));
        // Outside the window (a drag that left it).
        assert_eq!(at(-5.0, 540.0), (0.0, 0.0));
        assert_eq!(at(960.0, 1080.0), (0.0, 0.0));
        // A denser screen's wider zone.
        assert_eq!(edge_direction((5.0, 540.0), size, 6.0), (-1.0, 0.0));
    }
}
