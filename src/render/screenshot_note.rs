//! The front end's "Screenshot saved" note (the menus and lobby have no chat
//! feed). It is drawn with egui, after `Dump_Frame` has copied the frame out,
//! so it is in no screenshot.

use std::path::PathBuf;
use std::time::Instant;

/// How long the note stays, and how long it then takes to fade (seconds).
const HOLD: f32 = 2.0;
const FADE: f32 = 0.5;

pub struct Note {
    text: String,
    failed: bool,
    since: Instant,
}

impl Note {
    pub fn new(written: &Result<PathBuf, String>) -> Self {
        let (text, failed) = match written {
            Ok(path) => (format!("Screenshot saved: {}", path.file_name().unwrap_or_default().to_string_lossy()), false),
            Err(reason) => (format!("Screenshot failed: {reason}"), true),
        };
        Self { text, failed, since: Instant::now() }
    }

    pub fn done(&self) -> bool {
        self.since.elapsed().as_secs_f32() >= HOLD + FADE
    }

    /// Draws it in the top-left corner; it takes no input.
    pub fn show(&self, ctx: &egui::Context) {
        let opacity = opacity(self.since.elapsed().as_secs_f32());
        egui::Area::new(egui::Id::new("screenshot note")).anchor(egui::Align2::LEFT_TOP, [8.0, 8.0]).order(egui::Order::Foreground).interactable(false).show(ctx, |ui| {
            ui.multiply_opacity(opacity);
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                let color = if self.failed { egui::Color32::LIGHT_RED } else { egui::Color32::WHITE };
                ui.add(egui::Label::new(egui::RichText::new(&self.text).color(color)).extend());
            });
        });
    }
}

/// The note's opacity `age` seconds after it appeared.
fn opacity(age: f32) -> f32 {
    ((HOLD + FADE - age) / FADE).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_then_fades_out() {
        assert_eq!(opacity(0.0), 1.0);
        assert_eq!(opacity(HOLD), 1.0);
        assert_eq!(opacity(HOLD + FADE / 2.0), 0.5);
        assert_eq!(opacity(HOLD + FADE + 1.0), 0.0);
    }
}
