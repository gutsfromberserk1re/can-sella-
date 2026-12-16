// Keyframe easing presets and curve sampling. The properties that can be keyframed are
// listed in `inspect::KF_PROPS`.
use super::*;

pub const PRESETS: [&str; 5] = ["Linear", "Ease In", "Ease Out", "Ease In Out", "Hold"];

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
    /// Normalised value a new keyframe on `kf` starts from: what the control shows right now.
    pub fn value_for(&self, kf: &str) -> f32 {
        crate::inspect::kf_prop(kf).map_or(0.5, |p| self.shown(&p.p, Some(p.kf)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_between_keys() {
        let keys = [(0., 0.), (2., 1.)];
        assert_eq!(sample(&keys, 0, -1.), 0.);
        assert!((sample(&keys, 0, 1.) - 0.5).abs() < 1e-6);
        assert_eq!(sample(&keys, 0, 3.), 1.);
        // ease in starts slower than linear, ease out faster
        assert!(sample(&keys, 1, 0.5) < sample(&keys, 0, 0.5));
        assert!(sample(&keys, 2, 0.5) > sample(&keys, 0, 0.5));
        // hold keeps the first value until the next key
        assert_eq!(sample(&keys, 4, 1.99), 0.);
        assert_eq!(sample(&keys, 4, 2.), 1.);
    }
}
