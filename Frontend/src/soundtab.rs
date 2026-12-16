// Sound tab (inspector page 3). Every control feeds the ffmpeg filter chain in audio.rs, which
// builds both the preview you hear and the sound in the exported file.
use super::*;
use crate::inspect::{self as ins};
use crate::panels::*;

impl Editor {
    pub(crate) fn tab_sound(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if self.section(ui, c, 12, "Volume", 0) {
            self.srow(ui, c, &ins::VOLUME, None, None);
            self.srow(ui, c, &ins::PAN, None, None);
            self.toggle_row(ui, c, ins::MUTE, "Mute clip", false);
        }
        c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
        c.y += 8.;
        if self.section(ui, c, 13, "Fade", 0) {
            self.srow(ui, c, &ins::FADE_IN, None, None);
            self.srow(ui, c, &ins::FADE_OUT, None, None);
        }
        c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
        c.y += 8.;
        if self.section(ui, c, 14, "Equalizer", 8) {
            for (p, _) in &ins::EQ { self.srow(ui, c, p, None, None); }
        }
        c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
        c.y += 8.;
        if self.section(ui, c, 15, "Enhance", 0) {
            for (key, name) in ins::SOUND_TOGGLES { self.toggle_row(ui, c, key, name, false); }
        }
        c.y += 10.;
    }
}
