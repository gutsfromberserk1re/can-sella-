//! Pixel-level checks through the real GPU compositor (the same shader the preview and the export
//! use): every control must change the picture in the direction its name says. They need a wgpu
//! adapter and are skipped quietly where there is none. Set RENDER_OUT=<dir> to also dump pictures.
#![cfg(test)]

use std::{collections::HashMap, sync::OnceLock};

use crate::gpu::{GpuLayerFrame, GpuPreviewRenderer, LayerUniforms};
use crate::inspect::{self as ins, P};

const W: u32 = 960;
const H: u32 = 540;

// ---- pictures ---------------------------------------------------------------------------------

fn scene() -> &'static Vec<u8> {
    static S: OnceLock<Vec<u8>> = OnceLock::new();
    S.get_or_init(|| crate::fxtab::sample_scene(W, H))
}

/// Top 60 %: eight saturated hue columns at the HSL band centres. Bottom 40 %: a grey ramp.
const HUES: [f32; 8] = [0., 30., 60., 120., 180., 240., 270., 330.];
fn chart() -> &'static Vec<u8> {
    static S: OnceLock<Vec<u8>> = OnceLock::new();
    S.get_or_init(|| {
        let mut px = vec![255u8; (W * H * 4) as usize];
        for y in 0..H {
            for x in 0..W {
                let o = ((y * W + x) * 4) as usize;
                let rgb = if y < H * 6 / 10 {
                    hsv(HUES[(x * 8 / W) as usize], 0.8, 0.75)
                } else {
                    let g = (x as f32 / (W - 1) as f32 * 255.) as u8;
                    [g, g, g]
                };
                px[o..o + 3].copy_from_slice(&rgb);
            }
        }
        px
    })
}

fn hsv(h: f32, s: f32, v: f32) -> [u8; 3] {
    let (c, hp) = (v * s, h / 60.);
    let x = c * (1. - (hp % 2. - 1.).abs());
    let (r, g, b) = match hp as i32 { 0 => (c, x, 0.), 1 => (x, c, 0.), 2 => (0., c, x), 3 => (0., x, c), 4 => (x, 0., c), _ => (c, 0., x) };
    let m = v - c;
    [((r + m) * 255.) as u8, ((g + m) * 255.) as u8, ((b + m) * 255.) as u8]
}

#[derive(Clone)]
struct Img(Vec<u8>);

impl Img {
    fn at(&self, x: u32, y: u32) -> [f32; 4] {
        let o = ((y * W + x) * 4) as usize;
        [self.0[o] as f32, self.0[o + 1] as f32, self.0[o + 2] as f32, self.0[o + 3] as f32]
    }
    /// Mean r, g, b, a of a region (fractions of the picture).
    fn mean(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> [f32; 4] {
        let (xa, xb, ya, yb) = ((x0 * W as f32) as u32, (x1 * W as f32) as u32, (y0 * H as f32) as u32, (y1 * H as f32) as u32);
        let mut s = [0f64; 4];
        let mut n = 0f64;
        for y in ya..yb { for x in xa..xb { let p = self.at(x, y); for k in 0..4 { s[k] += p[k] as f64; } n += 1.; } }
        [(s[0] / n) as f32, (s[1] / n) as f32, (s[2] / n) as f32, (s[3] / n) as f32]
    }
    fn all(&self) -> [f32; 4] { self.mean(0., 0., 1., 1.) }
    /// Mean luma of a region.
    fn luma_in(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> f32 { let m = self.mean(x0, y0, x1, y1); 0.2126 * m[0] + 0.7152 * m[1] + 0.0722 * m[2] }
    /// Nothing of the clip is there: the black backdrop shows through.
    fn empty(&self, r: (f32, f32, f32, f32)) -> bool { self.luma_in(r.0, r.1, r.2, r.3) < 3. }
    /// The clip's picture is there (the sample scene is never darker than this).
    fn covered(&self, r: (f32, f32, f32, f32)) -> bool { self.luma_in(r.0, r.1, r.2, r.3) > 15. }
    fn luma_at(&self, x: u32, y: u32) -> f32 { let p = self.at(x, y); 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2] }
    fn luma(&self) -> f32 { let m = self.all(); 0.2126 * m[0] + 0.7152 * m[1] + 0.0722 * m[2] }
    fn lumas(&self) -> Vec<f32> { (0..H).flat_map(|y| (0..W).map(move |x| (x, y))).map(|(x, y)| self.luma_at(x, y)).collect() }
    fn luma_std(&self) -> f32 {
        let l = self.lumas();
        let m = l.iter().sum::<f32>() / l.len() as f32;
        (l.iter().map(|v| (v - m) * (v - m)).sum::<f32>() / l.len() as f32).sqrt()
    }
    /// Mean luma of the darkest / brightest tenth of the pixels.
    fn decile(&self, top: bool) -> f32 {
        let mut l = self.lumas();
        l.sort_by(|a, b| a.total_cmp(b));
        let n = l.len() / 10;
        let s: &[f32] = if top { &l[l.len() - n..] } else { &l[..n] };
        s.iter().sum::<f32>() / n as f32
    }
    /// Mean absolute difference over the colour channels.
    fn diff(&self, o: &Img) -> f32 {
        let mut s = 0f64;
        for (a, b) in self.0.chunks_exact(4).zip(o.0.chunks_exact(4)) { for k in 0..3 { s += (a[k] as f64 - b[k] as f64).abs(); } }
        (s / (self.0.len() / 4 * 3) as f64) as f32
    }
    /// Mean absolute difference of one channel (0 r, 1 g, 2 b, 3 a).
    fn chan_diff(&self, o: &Img, c: usize) -> f32 {
        (self.0.chunks_exact(4).zip(o.0.chunks_exact(4)).map(|(a, b)| (a[c] as f64 - b[c] as f64).abs()).sum::<f64>() / (self.0.len() / 4) as f64) as f32
    }
    /// Root-mean-square luma step between neighbouring pixels: high for sharp edges and noise, and
    /// it falls when edges are smeared out (a plain mean would not: a blurred edge has the same total
    /// step spread over more pixels).
    fn detail(&self) -> f32 {
        let (h, v) = (self.detail_dir(true), self.detail_dir(false));
        ((h * h + v * v) / 2.).sqrt()
    }
    /// Same, along one direction only.
    fn detail_dir(&self, horizontal: bool) -> f32 {
        let mut s = 0f64;
        for y in 0..H - 1 { for x in 0..W - 1 {
            let n = if horizontal { self.luma_at(x + 1, y) } else { self.luma_at(x, y + 1) };
            let d = (self.luma_at(x, y) - n) as f64;
            s += d * d;
        } }
        (s / ((W - 1) * (H - 1)) as f64).sqrt() as f32
    }
    fn unique_colours(&self) -> usize {
        let mut s = std::collections::HashSet::new();
        for p in self.0.chunks_exact(4) { s.insert([p[0], p[1], p[2]]); }
        s.len()
    }
    /// Colourfulness: mean of max(r,g,b) - min(r,g,b).
    fn chroma_in(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> f32 { let m = self.mean(x0, y0, x1, y1); m[0].max(m[1]).max(m[2]) - m[0].min(m[1]).min(m[2]) }
    fn flipped(&self) -> Img {
        let mut o = self.0.clone();
        for y in 0..H { for x in 0..W {
            let (a, b) = (((y * W + x) * 4) as usize, ((y * W + (W - 1 - x)) * 4) as usize);
            o[a..a + 4].copy_from_slice(&self.0[b..b + 4]);
        } }
        Img(o)
    }
}

// ---- rendering --------------------------------------------------------------------------------

fn pixels(src: &str) -> &'static Vec<u8> { if src == "chart" { chart() } else { scene() } }

fn compose(src: &'static str, u: LayerUniforms) -> Option<Img> {
    let layer = GpuLayerFrame { key: src, source_key: src, pixels: pixels(src), width: W, height: H, uniforms: u };
    match GpuPreviewRenderer::composite_rgba(&[layer], W, H) {
        Ok(p) => Some(Img(p)),
        Err(e) => { eprintln!("no GPU renderer here ({e}), render test skipped"); None }
    }
}

fn draw_at(src: &'static str, over: &[(&str, f32)], t: f64) -> Option<Img> {
    let m: HashMap<&str, f32> = over.iter().copied().collect();
    let get = |k: &str, d: f32| *m.get(k).unwrap_or(&d);
    compose(src, LayerUniforms::from_props(&ins::props_from_vals(&get), t))
}
// (not 0.5 s: sin(8 pi t) is exactly zero there, which hides the film-burn flicker)
fn draw(src: &'static str, over: &[(&str, f32)]) -> Option<Img> { draw_at(src, over, 0.37) }
fn base(src: &'static str) -> Option<Img> { draw(src, &[]) }
/// Normalised value for a real value of `p`.
fn n(p: &P, real: f32) -> (&'static str, f32) { (p.key, p.norm(real)) }

macro_rules! gpu { ($e:expr) => { match $e { Some(v) => v, None => return } }; }

fn dump(name: &str, img: &Img) {
    if let Ok(dir) = std::env::var("RENDER_OUT") {
        std::fs::create_dir_all(&dir).ok();
        std::fs::write(format!("{dir}/{name}.{W}x{H}.rgba"), &img.0).ok();
    }
}

// ---- tests ------------------------------------------------------------------------------------

#[test]
fn an_untouched_clip_renders_the_picture_unchanged() {
    let b = gpu!(base("scene"));
    dump("base", &b);
    let src = Img(scene().clone());
    assert!(b.diff(&src) < 1.0, "neutral render differs from the source by {}", b.diff(&src));
    assert!(b.mean(0., 0., 1., 1.)[3] > 254., "neutral render is not opaque");
    let c = gpu!(base("chart"));
    dump("chart", &c);
    assert!(c.diff(&Img(chart().clone())) < 1.0);
}

#[test]
fn light_controls_do_what_they_say() {
    let b = gpu!(base("scene"));
    let r = |over: &[(&str, f32)]| draw("scene", over).unwrap();
    let (l, s) = (b.luma(), b.luma_std());

    let up = r(&[n(&ins::LIGHT[0], 50.)]);
    let down = r(&[n(&ins::LIGHT[0], -50.)]);
    assert!(up.luma() > l + 8. && down.luma() < l - 8., "exposure: {} / {} / {}", down.luma(), l, up.luma());
    let (hi, lo) = (r(&[n(&ins::LIGHT[1], 50.)]), r(&[n(&ins::LIGHT[1], -50.)]));
    assert!(hi.luma_std() > s * 1.1 && lo.luma_std() < s * 0.9, "contrast: {} / {} / {}", lo.luma_std(), s, hi.luma_std());
    let (up, down) = (r(&[n(&ins::LIGHT[2], 50.)]), r(&[n(&ins::LIGHT[2], -50.)]));
    assert!(up.luma() > l + 8. && down.luma() < l - 8., "brightness: {} / {} / {}", down.luma(), l, up.luma());

    // highlights act on the bright end, shadows on the dark end
    let h = r(&[n(&ins::LIGHT[3], -60.)]);
    assert!(h.decile(true) < b.decile(true) - 4., "highlights -60 left the bright end at {} (was {})", h.decile(true), b.decile(true));
    assert!((h.decile(false) - b.decile(false)).abs() < (b.decile(true) - h.decile(true)) * 0.6, "highlights moved the dark end as much");
    let sh = r(&[n(&ins::LIGHT[5], 60.)]);
    assert!(sh.decile(false) > b.decile(false) + 3., "shadows +60 left the dark end at {} (was {})", sh.decile(false), b.decile(false));
    assert!((sh.decile(true) - b.decile(true)).abs() < (sh.decile(false) - b.decile(false)) * 0.6, "shadows moved the bright end as much");
    // black point: the dark end moves, the bright end hardly
    let bk = r(&[n(&ins::LIGHT[4], 60.)]);
    assert!((bk.decile(false) - b.decile(false)).abs() > 2., "black point did nothing to the dark end");
    assert!((bk.decile(true) - b.decile(true)).abs() < (bk.decile(false) - b.decile(false)).abs(), "black point moved the bright end more");
}

#[test]
fn colour_controls_do_what_they_say() {
    let b = gpu!(base("scene"));
    let c = base("chart").unwrap();
    let r = |over: &[(&str, f32)]| draw("scene", over).unwrap();
    let rb = |m: [f32; 4]| m[0] - m[2];

    let warm = r(&[n(&ins::COLOR[0], 50.)]);
    let cool = r(&[n(&ins::COLOR[0], -50.)]);
    assert!(rb(warm.all()) > rb(b.all()) + 8. && rb(cool.all()) < rb(b.all()) - 8., "temperature: {} / {} / {}", rb(cool.all()), rb(b.all()), rb(warm.all()));
    // tint: positive is magenta (green goes down), negative green
    let g = |i: &Img| { let m = i.all(); m[1] - (m[0] + m[2]) / 2. };
    let (mag, grn) = (r(&[n(&ins::COLOR[1], 50.)]), r(&[n(&ins::COLOR[1], -50.)]));
    assert!(g(&mag) < g(&b) - 4. && g(&grn) > g(&b) + 4., "tint: {} / {} / {}", g(&grn), g(&b), g(&mag));
    // saturation
    let grey = draw("chart", &[n(&ins::COLOR[2], -100.)]).unwrap();
    let m = grey.mean(0., 0., 1., 0.55);
    assert!(m[0].max(m[1]).max(m[2]) - m[0].min(m[1]).min(m[2]) < 3., "saturation -100 is not grey: {m:?}");
    let sat = draw("chart", &[n(&ins::COLOR[2], 60.)]).unwrap();
    assert!(sat.chroma_in(0., 0., 1., 0.55) > c.chroma_in(0., 0., 1., 0.55) + 8., "saturation +60 does not add colour");
    let half = draw("chart", &[n(&ins::COLOR[2], -50.)]).unwrap();
    assert!(half.chroma_in(0., 0., 1., 0.55) < c.chroma_in(0., 0., 1., 0.55) * 0.75, "saturation -50 does not take colour out");
    // vibrance: boosts dull colours more than vivid ones
    let vb = r(&[n(&ins::COLOR[3], 60.)]);
    assert!(vb.chroma_in(0., 0., 1., 1.) > b.chroma_in(0., 0., 1., 1.) + 1., "vibrance +60 does not add colour");
}

#[test]
fn hsl_bands_move_only_their_own_colours() {
    let c = gpu!(base("chart"));
    let col = |i: &Img, band: usize| { let x0 = band as f32 / 8.; i.chroma_in(x0 + 0.02, 0.05, x0 + 0.105, 0.55) };
    for band in 0..8usize {
        let sat = ins::HSL_KEYS[band + 1][1];
        let p = P::new(sat, "", -100., 100., 0., 0, "");
        let out = draw("chart", &[n(&p, -100.)]).unwrap();
        let (mine, opposite) = (col(&out, band) / col(&c, band), col(&out, (band + 4) % 8) / col(&c, (band + 4) % 8));
        assert!(mine < 0.55, "band {band} saturation -100 left its colour at {mine}");
        assert!(opposite > 0.9, "band {band} saturation also changed the opposite colour ({opposite})");
        // hue: its colour changes, the opposite one stays
        let hp = P::new(ins::HSL_KEYS[band + 1][0], "", -100., 100., 0., 0, "");
        let out = draw("chart", &[n(&hp, 60.)]).unwrap();
        let x0 = band as f32 / 8.;
        let moved = out.mean(x0 + 0.02, 0.05, x0 + 0.105, 0.55).iter().zip(c.mean(x0 + 0.02, 0.05, x0 + 0.105, 0.55)).map(|(a, b)| (a - b).abs()).sum::<f32>();
        assert!(moved > 20., "band {band} hue +60 left its colour as it was ({moved})");
        // lightness
        let lp = P::new(ins::HSL_KEYS[band + 1][2], "", -100., 100., 0., 0, "");
        let out = draw("chart", &[n(&lp, 60.)]).unwrap();
        let (a, b) = (out.mean(x0 + 0.02, 0.05, x0 + 0.105, 0.55), c.mean(x0 + 0.02, 0.05, x0 + 0.105, 0.55));
        assert!(a[0] + a[1] + a[2] > b[0] + b[1] + b[2] + 20., "band {band} lightness +60 did not lighten its colour");
    }
    // "all colours" touches everything
    let all = draw("chart", &[n(&P::new(ins::HSL_KEYS[0][1], "", -100., 100., 0., 0, ""), -100.)]).unwrap();
    assert!(all.chroma_in(0., 0.05, 1., 0.55) < c.chroma_in(0., 0.05, 1., 0.55) * 0.3, "all-colours saturation -100 leaves colour");
}

#[test]
fn colour_wheels_tint_their_own_tonal_range() {
    let b = gpu!(base("chart"));
    // wheels live in -1..1 (not normalised); the ramp (bottom 40 %) is dark at the left, bright at the right
    let regions = [(0.02, 0.7, 0.2, 0.95), (0.4, 0.7, 0.6, 0.95), (0.8, 0.7, 0.98, 0.95)];
    for (i, w) in ins::WHEELS.iter().enumerate() {
        let out = draw("chart", &[(w.x, 1.0), (w.y, 0.5)]).unwrap();
        let d: Vec<f32> = regions.iter().map(|r| out.chroma_in(r.0, r.1, r.2, r.3) - b.chroma_in(r.0, r.1, r.2, r.3)).collect();
        println!("{:<11} tint added to shadows / midtones / highlights: {:.1} / {:.1} / {:.1}", w.name, d[0], d[1], d[2]);
        if i == 3 {
            assert!(d.iter().all(|v| *v > 3.), "master wheel should tint every tone: {d:?}");
        } else {
            assert!(d[i] > 3. && d[i] >= d[0].max(d[1]).max(d[2]) - 0.001, "{} wheel should tint its own range most: {d:?}", w.name);
        }
        let l = draw("chart", &[n(&w.luma, 60.)]).unwrap();
        assert!(l.diff(&b) > 0.5, "{} luma did nothing", w.name);
    }
}

#[test]
fn levels_and_curves_remap_the_tones() {
    let b = gpu!(base("chart"));
    let ramp = |i: &Img, u: f32| i.luma_at((u * (W - 1) as f32) as u32, H * 4 / 5);
    // black point 100 crushes everything under it
    let lv = draw("chart", &[n(&ins::LEVELS[0], 100.)]).unwrap();
    // input 76 is under the black point, input 242 maps to (242 - 100) / 155 of the range
    assert!(ramp(&lv, 0.3) < 3. && (ramp(&lv, 0.95) - 234.).abs() < 8., "levels black 100: {} {}", ramp(&lv, 0.3), ramp(&lv, 0.95));
    let lv = draw("chart", &[n(&ins::LEVELS[2], 128.)]).unwrap();
    assert!(ramp(&lv, 0.55) > 250., "levels white 128 does not clip the highlights: {}", ramp(&lv, 0.55));
    let (bright, dark) = (draw("chart", &[n(&ins::LEVELS[1], 2.)]).unwrap(), draw("chart", &[n(&ins::LEVELS[1], 0.5)]).unwrap());
    assert!(ramp(&bright, 0.5) > ramp(&b, 0.5) + 15. && ramp(&dark, 0.5) < ramp(&b, 0.5) - 15., "levels gamma: {} {} {}", ramp(&dark, 0.5), ramp(&b, 0.5), ramp(&bright, 0.5));

    // curves: master lifts / drops the mid-tones, a single channel only moves its own channel
    let curve = |ch: usize, pts: &[(f32, f32)]| {
        let mut v: HashMap<&'static str, f32> = HashMap::new();
        ins::set_curve(&mut v, ch, pts);
        let over: Vec<(&str, f32)> = v.into_iter().collect();
        draw("chart", &over).unwrap()
    };
    let lift = curve(0, &[(0., 0.), (0.5, 0.75), (1., 1.)]);
    let crush = curve(0, &[(0., 0.), (0.5, 0.25), (1., 1.)]);
    assert!(ramp(&lift, 0.5) > ramp(&b, 0.5) + 30. && ramp(&crush, 0.5) < ramp(&b, 0.5) - 30., "master curve: {} {} {}", ramp(&crush, 0.5), ramp(&b, 0.5), ramp(&lift, 0.5));
    assert!((ramp(&lift, 0.0) - ramp(&b, 0.0)).abs() < 4. && (ramp(&lift, 1.0) - ramp(&b, 1.0)).abs() < 4., "master curve moved its end points");
    for (ch, name) in [(1, "red"), (2, "green"), (3, "blue")] {
        let o = curve(ch, &[(0., 0.), (0.5, 0.8), (1., 1.)]);
        let d: Vec<f32> = (0..3).map(|k| o.chan_diff(&b, k)).collect();
        assert!(d[ch - 1] > 4. && d.iter().enumerate().all(|(k, v)| k == ch - 1 || *v < 0.3 * d[ch - 1]), "{name} curve moved the wrong channels: {d:?}");
    }
}

#[test]
fn transform_crop_distort_and_opacity_move_the_picture() {
    let b = gpu!(base("scene"));
    let r = |over: &[(&str, f32)]| draw("scene", over).unwrap();
    // opacity
    // (the clip is laid over a black backdrop, so half opacity is half the light)
    let half = r(&[n(&ins::OPACITY, 50.)]);
    let ratio = half.luma_in(0.3, 0.3, 0.7, 0.7) / b.luma_in(0.3, 0.3, 0.7, 0.7);
    assert!((ratio - 0.5).abs() < 0.05, "opacity 50 gave {ratio} of the light");
    assert!(r(&[n(&ins::OPACITY, 0.)]).empty((0., 0., 1., 1.)), "opacity 0 still shows the clip");
    // position: +480 px of 1920 moves the picture a quarter of its width right, leaving the left clear
    let moved = r(&[n(&ins::POS_X, 480.)]);
    assert!(moved.empty((0.02, 0.4, 0.2, 0.6)) && moved.covered((0.6, 0.4, 0.9, 0.6)), "position X +480 did not slide the picture right");
    let left = r(&[n(&ins::POS_X, -480.)]);
    assert!(left.empty((0.8, 0.4, 0.98, 0.6)) && left.covered((0.1, 0.4, 0.4, 0.6)), "position X -480 did not slide the picture left");
    let down = r(&[n(&ins::POS_Y, 270.)]);
    assert!(down.empty((0.4, 0.02, 0.6, 0.2)) && down.covered((0.4, 0.6, 0.6, 0.9)), "position Y +270 did not move the picture down");
    // scale
    let small = r(&[n(&ins::SCALE, 50.)]);
    assert!(small.empty((0.02, 0.02, 0.2, 0.2)) && small.covered((0.4, 0.4, 0.6, 0.6)), "scale 50 does not shrink the picture");
    let big = r(&[n(&ins::SCALE, 200.)]);
    assert!(big.diff(&b) > 5. && big.covered((0., 0., 0.2, 0.2)), "scale 200 does not zoom in");
    // rotation: 90 degrees turns the 16:9 picture on its side, so the corners are clear
    let rot = r(&[n(&ins::ROTATION, 90.)]);
    assert!(rot.empty((0.0, 0.4, 0.12, 0.6)) && rot.covered((0.4, 0.0, 0.6, 0.1)), "rotation 90 should turn the 16:9 picture on its side");
    assert!(rot.diff(&b) > 10.);
    // crop: left 480 px of 1920 = a quarter of the width
    for (i, region) in [(0, (0.0, 0.3, 0.2, 0.7)), (1, (0.8, 0.3, 1.0, 0.7)), (2, (0.3, 0.0, 0.7, 0.2)), (3, (0.3, 0.8, 0.7, 1.0))] {
        let px = if i < 2 { 480. } else { 270. };
        let o = r(&[n(&ins::CROP[i], px)]);
        assert!(o.empty(region), "crop {} {px} left the cropped edge showing", ["left", "right", "top", "bottom"][i]);
        assert!(o.covered((0.4, 0.4, 0.6, 0.6)), "crop {i} ate the centre");
    }
    // distort: each corner offset changes its own corner
    for (i, (cx, cy)) in [(0.04f32, 0.05f32), (0.96, 0.05), (0.04, 0.95), (0.96, 0.95)].iter().enumerate() {
        let o = r(&[n(&ins::DISTORT[i], 200.)]);
        let near = (o.luma_in(cx - 0.03, cy - 0.03, cx + 0.03, cy + 0.03) - b.luma_in(cx - 0.03, cy - 0.03, cx + 0.03, cy + 0.03)).abs();
        let far = (o.luma_in(0.45, 0.45, 0.55, 0.55) - b.luma_in(0.45, 0.45, 0.55, 0.55)).abs();
        assert!(near > 5. && near > far, "distort corner {i}: moved its own corner by {near}, the centre by {far}");
    }
}

#[test]
fn every_effect_changes_the_picture_and_bypass_restores_it() {
    let b = gpu!(base("scene"));
    println!("{:<12} {:>8}", "effect", "diff");
    for fx in &ins::FX {
        let o = draw("scene", &[(fx.on, 1.)]).unwrap();
        dump(&format!("fx-{}", fx.id), &o);
        let d = o.diff(&b);
        println!("{:<12} {:>8.2}", fx.id, d);
        assert!(d > 0.15, "{} at its defaults leaves the picture alone (diff {d})", fx.name);
        let off = draw("scene", &[(fx.on, 1.), (fx.off, 1.)]).unwrap();
        assert!(off.diff(&b) < 0.05, "bypassed {} still changes the picture ({})", fx.name, off.diff(&b));
    }
}

#[test]
fn every_effect_parameter_changes_the_picture() {
    let _ = gpu!(base("scene"));
    for fx in &ins::FX {
        let modes = fx.mode.map_or(1, |(_, names)| names.len());
        for p in fx.params {
            let mut best = 0f32;
            for m in 0..modes {
                if p.modes != 0 && p.modes & (1 << m) == 0 { continue; }
                let mut set = |v: f32| {
                    let mut over = vec![(fx.on, 1.), (p.key, v)];
                    if let Some((mk, _)) = fx.mode { over.push((mk, m as f32)); }
                    draw("scene", &over).unwrap()
                };
                let shots: Vec<Img> = [0., 0.1, 0.37, 0.6, 0.83, 1.].iter().map(|v| set(*v)).collect();
                for a in 0..shots.len() { for c in a + 1..shots.len() { best = best.max(shots[a].diff(&shots[c])); } }
            }
            println!("{:<12} {:<14} {:>8.3}", fx.id, p.label, best);
            assert!(best > 0.05, "{} / {} does not change the picture (best diff {best})", fx.name, p.label);
        }
    }
}

#[test]
fn effects_do_what_their_names_say() {
    let b = gpu!(base("scene"));
    let fx = |id: &str| ins::FX.iter().find(|f| f.id == id).unwrap();
    let set = |id: &str, vals: &[(&str, f32)]| {
        let f = fx(id);
        let mut over = vec![(f.on, 1.)];
        for (name, real) in vals {
            let p = f.params.iter().find(|p| p.label == *name).unwrap_or_else(|| panic!("{id} has no {name}"));
            over.push(n(p, *real));
        }
        draw("scene", &over).unwrap()
    };
    let with_mode = |id: &str, mode: usize, vals: &[(&str, f32)]| {
        let f = fx(id);
        let mut over = vec![(f.on, 1.), (f.mode.unwrap().0, mode as f32)];
        for (name, real) in vals {
            let p = f.params.iter().find(|p| p.label == *name).unwrap();
            over.push(n(p, *real));
        }
        draw("scene", &over).unwrap()
    };

    // blur softens, sharpen crisps
    let blur_detail = |a: f32| set("blur", &[("Amount", a)]).detail();
    let (d20, d60, d100) = (blur_detail(20.), blur_detail(60.), blur_detail(100.));
    println!("blur detail: none {:.3}, 20 % {d20:.3}, 60 % {d60:.3}, 100 % {d100:.3}", b.detail());
    assert!(d20 < b.detail() && d60 < d20 && d100 < d60 && d100 < b.detail() * 0.6, "blur should soften more with more amount");
    let motion = with_mode("blur", 1, &[("Amount", 60.), ("Angle", 0.)]);
    assert!(motion.detail_dir(true) < b.detail_dir(true) * 0.7 && motion.detail_dir(false) > motion.detail_dir(true) * 1.1,
        "motion blur at 0 degrees should blur horizontally: h {} -> {}, v {} -> {}", b.detail_dir(true), motion.detail_dir(true), b.detail_dir(false), motion.detail_dir(false));
    let zoom = with_mode("blur", 2, &[("Amount", 60.)]);
    assert!(zoom.detail() < b.detail() * 0.9, "zoom blur does not soften: {} -> {}", b.detail(), zoom.detail());
    let sharp = set("sharpen", &[("Amount", 100.), ("Threshold", 0.)]);
    assert!(sharp.detail() > b.detail() * 1.1, "sharpen: detail {} -> {}", b.detail(), sharp.detail());

    // pixelate: far fewer different colours, flat blocks
    let pix = set("pixelate", &[("Size", 60.), ("Blend", 100.)]);
    assert!(pix.unique_colours() * 4 < b.unique_colours() && pix.detail() < b.detail() * 0.9, "pixelate: {} -> {} colours", b.unique_colours(), pix.unique_colours());
    // posterize: only `levels` distinct values per channel
    let post = set("posterize", &[("Levels", 4.), ("Blend", 100.)]);
    let values: std::collections::HashSet<u8> = post.0.chunks_exact(4).map(|p| p[0]).collect();
    assert!(values.len() <= 5, "posterize 4 levels left {} red values", values.len());
    // vignette darkens the corners, not the middle
    let vig = set("vignette", &[("Amount", 80.)]);
    let corner = |i: &Img| i.mean(0., 0., 0.12, 0.12)[..3].iter().sum::<f32>();
    let centre = |i: &Img| i.mean(0.4, 0.4, 0.6, 0.6)[..3].iter().sum::<f32>();
    assert!(corner(&vig) < corner(&b) * 0.75 && centre(&vig) > centre(&b) * 0.95, "vignette corners {} -> {}, centre {} -> {}", corner(&b), corner(&vig), centre(&b), centre(&vig));
    // halation: glow round bright areas brightens the picture
    let hal = set("halation", &[("Amount", 100.), ("Threshold", 40.)]);
    assert!(hal.luma() > b.luma() + 0.5, "halation does not add glow: {} -> {}", b.luma(), hal.luma());
    // film burn and light leak add warm light
    for id in ["filmBurn", "lightLeak"] {
        let o = set(id, &[("Amount", 100.), ("Warmth", 100.)]);
        assert!(o.luma() > b.luma() + 1., "{id} adds no light: {} -> {}", b.luma(), o.luma());
        assert!(o.all()[0] - o.all()[2] > b.all()[0] - b.all()[2], "{id} is not warm");
    }
    // grain: noise in a flat patch (the sky)
    let sky = |i: &Img| { let mut v = Vec::new(); for y in 20..60 { for x in 20..60 { v.push(i.luma_at(x, y)); } } let m = v.iter().sum::<f32>() / v.len() as f32; (v.iter().map(|a| (a - m) * (a - m)).sum::<f32>() / v.len() as f32).sqrt() };
    let grain = set("grain", &[("Amount", 80.), ("Size", 1.)]);
    assert!(sky(&grain) > sky(&b) + 1.5, "grain adds no noise to flat sky: {} -> {}", sky(&b), sky(&grain));
    // chromatic aberration pulls red and blue apart and leaves green
    let chr = set("chromatic", &[("Amount", 100.), ("Offset", 30.)]);
    let (r, g, bl) = (chr.chan_diff(&b, 0), chr.chan_diff(&b, 1), chr.chan_diff(&b, 2));
    assert!(r > 0.3 && bl > 0.3 && g < 0.5 * r.min(bl), "chromatic: diffs r {r} g {g} b {bl}");
    // scanlines: rows alternate
    let sl = set("scanlines", &[("Spacing", 10.), ("Amount", 80.)]);
    assert!(sl.detail_dir(false) > b.detail_dir(false) * 1.5, "scanlines add no row structure: {} -> {}", b.detail_dir(false), sl.detail_dir(false));
    // halftone: dots
    let ht = set("halftone", &[("Size", 12.)]);
    assert!(ht.detail() > b.detail() * 1.3, "halftone adds no dot pattern: {} -> {}", b.detail(), ht.detail());
    // mirror flips left to right
    let mir = set("mirror", &[]);
    assert!(mir.diff(&b.flipped()) < 1.5 && mir.diff(&b) > 5., "mirror is not a horizontal flip ({} from the flipped source)", mir.diff(&b.flipped()));
    // camera shake moves the picture, differently at different times
    let f = fx("shake");
    let over = |t: f64| draw_at("scene", &[(f.on, 1.), n(&f.params[0], 100.)], t).unwrap();
    let (s1, s2) = (over(0.31), over(0.77));
    assert!(s1.diff(&b) > 1. && s1.diff(&s2) > 1., "shake: {} / {}", s1.diff(&b), s1.diff(&s2));
    // sine waves ripple the picture, and move over time
    let f = fx("sineWaves");
    let over = |t: f64| draw_at("scene", &[(f.on, 1.), n(&f.params[0], 60.), n(&f.params[2], 4.)], t).unwrap();
    let (w1, w2) = (over(0.1), over(0.4));
    assert!(w1.diff(&b) > 1. && w1.diff(&w2) > 0.5, "sine waves: {} / {}", w1.diff(&b), w1.diff(&w2));
    // CRT: tinted by its hue, with rows
    let red = set("crt", &[("Amount", 100.), ("Tint Hue", 0.)]);
    let blue = set("crt", &[("Amount", 100.), ("Tint Hue", 240.)]);
    let rb = |i: &Img| i.all()[0] - i.all()[2];
    assert!(rb(&red) > rb(&blue) + 5., "CRT tint hue: red {} blue {}", rb(&red), rb(&blue));
    // rows: a spacing of 1 px has no visible rows, 10 px has plainly visible ones, and 5 px sits in between
    let rows = |s: f32| set("crt", &[("Amount", 100.), ("Line Spacing", s)]).detail_dir(false);
    let (r1, r5, r10) = (rows(1.), rows(5.), rows(10.));
    println!("CRT row detail: spacing 1 {r1:.2}, 5 {r5:.2}, 10 {r10:.2}");
    assert!(r10 > r1 * 1.15 && r5 > r1 * 1.05, "CRT Line Spacing does not make rows: {r1} / {r5} / {r10}");
}

#[test]
fn every_transition_changes_the_picture_while_it_runs() {
    let b = gpu!(base("scene"));
    for kind in crate::compose::TRANSITIONS {
        let at = |progress: f32| {
            let get = |_: &str, d: f32| d;
            let u = LayerUniforms::from_props_with_transition(&ins::props_from_vals(&get), 0.5, Some((kind, progress)));
            compose("scene", u).unwrap()
        };
        let mid = at(0.5);
        dump(&format!("transition-{kind}"), &mid);
        let moved = mid.diff(&b).max(mid.chan_diff(&b, 3));
        assert!(moved > 2., "{kind} at 50 % leaves the picture as it is ({moved})");
        let done = at(1.0);
        assert!(done.diff(&b) < 1.5 && done.chan_diff(&b, 3) < 2., "{kind} at 100 % does not end on the clip: {} / {}", done.diff(&b), done.chan_diff(&b, 3));
    }
}
