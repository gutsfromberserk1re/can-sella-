// Keyframe property metadata, curve sampling, and easing presets.
use super::*;

// (group, label, keyframe key, value key, default 0..1, low, high, unit, colour)
pub type Prop = (&'static str, &'static str, &'static str, &'static str, f32, f32, f32, &'static str, (u8, u8, u8));
pub const PROPS: [Prop; 7] = [
    ("Transform", "Position X", "kf.x", "t.x", 0.5, -960., 960., " px", (255, 110, 110)),
    ("Transform", "Position Y", "kf.y", "t.y", 0.5, -540., 540., " px", (100, 220, 140)),
    ("Transform", "Scale", "kf.scale", "t.scale", 0.5, 0., 200., "%", (120, 160, 255)),
    ("Transform", "Rotation", "kf.rot", "t.rot", 0., 0., 360., "\u{00B0}", (250, 190, 80)),
    ("Transform", "Opacity", "kf.op", "t.op", 1., 0., 100., "%", (190, 130, 250)),
    ("Crop", "Crop", "kf.crop", "crop", 0., 0., 100., "", (90, 210, 225)),
    ("Distort", "Distort", "kf.distort", "distort", 0., 0., 100., "", (240, 130, 190)),
];
pub const PRESETS: [&str; 5] = ["Linear", "Ease In", "Ease Out", "Ease In Out", "Hold"];

pub fn prop_by_kf(kf: &str) -> Option<Prop> {
    PROPS.iter().copied().find(|p| p.2 == kf)
}

fn shape(preset: usize, t: f32) -> f32 {
    match preset {
        1 => t * t * t,
        2 => 1. - (1. - t).powi(3),
        3 => t * t * (3. - 2. * t),
        4 => if t >= 1. { 1. } else { 0. },
        _ => t,
    }
}

/// Value at `time`; `keys` are (time, value) sorted by time and not empty.
pub fn sample(keys: &[(f32, f32)], preset: usize, time: f32) -> f32 {
    if time <= keys[0].0 { return keys[0].1; }
    for w in keys.windows(2) {
        let ((t0, v0), (t1, v1)) = (w[0], w[1]);
        if time <= t1 { return v0 + (v1 - v0) * shape(preset, (time - t0) / (t1 - t0).max(0.001)); }
    }
    keys[keys.len() - 1].1
}

impl Editor {
    /// Current normalised value of a property, stored into new keyframes.
    pub fn value_for(&self, kf: &str) -> f32 {
        PROPS.iter().find(|p| p.2 == kf).map_or(0.5, |p| *self.vals.get(p.3).unwrap_or(&p.4))
    }
}
