//! "Auto" in the Light and Color sections. Looks at the frame under the playhead (the clip's
//! own picture, before any grading) and works out the controls: Light brings the middle grey up
//! to a comfortable level, stretches the tonal range and eases clipped highlights and crushed
//! shadows; Color neutralises a colour cast (grey world on the mid-tones).
use crate::inspect::{self as ins};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Which { Light, Color }

fn luma(r: f32, g: f32, b: f32) -> f32 { 0.2126 * r + 0.7152 * g + 0.0722 * b }

/// Returns (control key, normalised value) pairs for the controls the button owns.
pub fn analyse(rgba: &[u8], which: Which) -> Vec<(&'static str, f32)> {
    match which { Which::Light => light(rgba), Which::Color => color(rgba) }
}

fn light(rgba: &[u8]) -> Vec<(&'static str, f32)> {
    let mut hist = [0u32; 256];
    let mut total = 0u32;
    for px in rgba.chunks_exact(4).step_by(3) {
        if px[3] < 8 { continue; }
        let y = luma(px[0] as f32, px[1] as f32, px[2] as f32) / 255.;
        hist[(y * 255.).round() as usize] += 1;
        total += 1;
    }
    let mut out = vec![(ins::LIGHT[2].key, ins::LIGHT[2].norm(0.)), (ins::LIGHT[4].key, ins::LIGHT[4].norm(0.))];
    if total == 0 { return Vec::new(); }
    let pct = |p: f32| -> f32 {
        let (mut acc, want) = (0u32, (p * total as f32) as u32);
        for (i, h) in hist.iter().enumerate() { acc += h; if acc > want { return i as f32 / 255.; } }
        1.
    };
    let (median, lo, hi) = (pct(0.5).clamp(0.06, 0.94), pct(0.005), pct(0.995));

    // exposure: the shader multiplies by 2^(value / 25)
    let mult = (0.46 / median).clamp(0.5, 2.0);
    let exposure = 25. * mult.log2();
    // contrast: the shader scales around 0.5 by 2^(value / 100)
    let (lo2, hi2) = ((lo * mult).min(1.), (hi * mult).min(1.));
    let factor = (0.88 / (hi2 - lo2).max(0.2)).clamp(0.8, 1.5);
    let contrast = 100. * factor.log2();
    // what is still clipped after the exposure move
    let share = |pred: &dyn Fn(f32) -> bool| (0..256).filter(|&i| pred(i as f32 / 255. * mult)).map(|i| hist[i] as f32).sum::<f32>() / total as f32;
    let (hot, dark) = (share(&|y| y > 0.97), share(&|y| y < 0.04));
    let highlights = if hot > 0.02 { -(20. + 400. * hot).min(60.) } else { 0. };
    let shadows = if dark > 0.06 { (15. + 300. * dark).min(50.) } else { 0. };

    out.push((ins::LIGHT[0].key, ins::LIGHT[0].norm(if exposure.abs() < 1. { 0. } else { exposure })));
    out.push((ins::LIGHT[1].key, ins::LIGHT[1].norm(if contrast.abs() < 8. { 0. } else { contrast })));
    out.push((ins::LIGHT[3].key, ins::LIGHT[3].norm(highlights)));
    out.push((ins::LIGHT[5].key, ins::LIGHT[5].norm(shadows)));
    out
}

fn color(rgba: &[u8]) -> Vec<(&'static str, f32)> {
    let (mut r, mut g, mut b, mut n) = (0f64, 0f64, 0f64, 0f64);
    for px in rgba.chunks_exact(4).step_by(3) {
        if px[3] < 8 { continue; }
        let (pr, pg, pb) = (px[0] as f32 / 255., px[1] as f32 / 255., px[2] as f32 / 255.);
        let y = luma(pr, pg, pb);
        // mid-tones that are not strongly coloured by themselves
        if !(0.12..0.88).contains(&y) || pr.max(pg).max(pb) - pr.min(pg).min(pb) > 0.5 { continue; }
        r += pr as f64; g += pg as f64; b += pb as f64; n += 1.;
    }
    if n < 16. { return Vec::new(); }
    let (r, g, b) = (r / n, g / n, b / n);
    let g = g.max(0.02);
    // warm cast (more red than blue) needs a negative temperature
    let temp = (-(r - b) / g * 100. * 0.9).clamp(-60., 60.) as f32;
    // too much green is answered with magenta, which is positive tint
    let tint = ((g - (r + b) / 2.) / g * 100. * 0.9).clamp(-40., 40.) as f32;
    vec![(ins::COLOR[0].key, ins::COLOR[0].norm(temp)), (ins::COLOR[1].key, ins::COLOR[1].norm(tint))]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(r: u8, g: u8, b: u8) -> Vec<u8> { std::iter::repeat([r, g, b, 255]).take(64 * 64).flatten().collect() }
    /// A horizontal ramp from `lo` to `hi` grey.
    fn ramp(lo: u8, hi: u8) -> Vec<u8> {
        (0..64 * 64).flat_map(|i| { let v = lo as f32 + (hi - lo) as f32 * (i % 64) as f32 / 63.; [v as u8, v as u8, v as u8, 255] }).collect()
    }
    fn get(v: &[(&'static str, f32)], p: &ins::P) -> f32 { v.iter().find(|(k, _)| *k == p.key).map_or(0., |(_, n)| p.real(*n)) }

    #[test]
    fn light_lifts_dark_and_lowers_bright_pictures() {
        let dark = analyse(&ramp(5, 90), Which::Light);
        assert!(get(&dark, &ins::LIGHT[0]) > 5., "dark picture exposure {}", get(&dark, &ins::LIGHT[0]));
        let bright = analyse(&ramp(150, 255), Which::Light);
        assert!(get(&bright, &ins::LIGHT[0]) < -3., "bright picture exposure {}", get(&bright, &ins::LIGHT[0]));
    }

    #[test]
    fn light_recovers_clipped_highlights_and_crushed_shadows() {
        // a dim picture (so the exposure move lifts it) with a tenth of it blown out
        let mut blown = ramp(40, 140);
        for px in blown.chunks_exact_mut(4).take(64 * 64 / 8) { px[..3].fill(255); }
        let v = analyse(&blown, Which::Light);
        assert!(get(&v, &ins::LIGHT[3]) < -20., "clipped highlights should be pulled down: {}", get(&v, &ins::LIGHT[3]));
        // and one with a fifth of it black
        let mut crushed = ramp(60, 180);
        for px in crushed.chunks_exact_mut(4).take(64 * 64 / 5) { px[..3].fill(0); }
        let v = analyse(&crushed, Which::Light);
        assert!(get(&v, &ins::LIGHT[5]) > 15., "crushed shadows should be lifted: {}", get(&v, &ins::LIGHT[5]));
    }

    #[test]
    fn light_stretches_flat_pictures_and_leaves_good_ones() {
        let flat_look = analyse(&ramp(90, 170), Which::Light);
        assert!(get(&flat_look, &ins::LIGHT[1]) > 5., "flat picture contrast {}", get(&flat_look, &ins::LIGHT[1]));
        let good = analyse(&ramp(10, 245), Which::Light);
        assert!(get(&good, &ins::LIGHT[0]).abs() < 4. && get(&good, &ins::LIGHT[1]).abs() < 12., "well exposed picture was changed: {good:?}");
    }

    #[test]
    fn colour_neutralises_casts() {
        let warm = analyse(&flat(180, 130, 90), Which::Color);
        assert!(get(&warm, &ins::COLOR[0]) < -10., "warm cast temperature {}", get(&warm, &ins::COLOR[0]));
        let cold = analyse(&flat(90, 130, 190), Which::Color);
        assert!(get(&cold, &ins::COLOR[0]) > 10., "cold cast temperature {}", get(&cold, &ins::COLOR[0]));
        let green = analyse(&flat(100, 150, 100), Which::Color);
        assert!(get(&green, &ins::COLOR[1]) > 5., "green cast tint {}", get(&green, &ins::COLOR[1]));
        let neutral = analyse(&flat(128, 128, 128), Which::Color);
        assert!(get(&neutral, &ins::COLOR[0]).abs() < 1. && get(&neutral, &ins::COLOR[1]).abs() < 1., "{neutral:?}");
    }

    #[test]
    fn empty_pictures_change_nothing() {
        assert!(analyse(&[], Which::Light).is_empty() && analyse(&[], Which::Color).is_empty());
    }
}
