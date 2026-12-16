//! Everything the inspector edits, in one place: the name, range, default and unit of every
//! control, and how the values map onto Stella's `props` schema that the GPU shader reads.
//!
//! The editor stores every control normalised (0..1) under its key, so keyframes, per-clip looks
//! and the sliders all share one representation. A [`P`] converts between that and real units.
use serde_json::{json, Value};

/// Reads a stored control: `get(key, default_normalised)`.
pub type Get<'a> = &'a dyn Fn(&str, f32) -> f32;

/// One numeric control.
#[derive(Clone, Copy, Debug)]
pub struct P {
    pub key: &'static str,
    pub label: &'static str,
    pub lo: f32,
    pub hi: f32,
    pub def: f32,
    /// Decimals shown.
    pub dec: usize,
    /// Suffix shown after the value, with its leading space if it wants one.
    pub unit: &'static str,
    /// Only shown while the effect's mode chip equals one of the set bits (0 = always).
    pub modes: u8,
}

impl P {
    pub const fn new(key: &'static str, label: &'static str, lo: f32, hi: f32, def: f32, dec: usize, unit: &'static str) -> P {
        P { key, label, lo, hi, def, dec, unit, modes: 0 }
    }
    pub const fn only(mut self, modes: u8) -> P { self.modes = modes; self }
    /// Normalised -> real units.
    pub fn real(&self, n: f32) -> f32 { self.lo + n.clamp(0., 1.) * (self.hi - self.lo) }
    /// Real units -> normalised (clamped).
    pub fn norm(&self, v: f32) -> f32 { ((v - self.lo) / (self.hi - self.lo)).clamp(0., 1.) }
    /// The default, normalised.
    pub const fn dn(&self) -> f32 { (self.def - self.lo) / (self.hi - self.lo) }
    /// Current real value.
    pub fn val(&self, get: Get) -> f32 { self.real(get(self.key, self.dn())) }
    /// Name of the JSON field this control feeds (the last part of its key).
    pub fn json(&self) -> &'static str { self.key.rsplit('.').next().unwrap_or(self.key) }
    /// Text shown in the value box (-0 shown as 0).
    pub fn show(&self, real: f32) -> String {
        let r = if real.abs() < 0.5 / 10f32.powi(self.dec as i32) { 0. } else { real };
        if self.key == PAN.key {
            return match r.round() as i32 { 0 => "Center".into(), n if n < 0 => format!("L {}", -n), n => format!("R {n}") };
        }
        format!("{:.*}{}", self.dec, r, self.unit)
    }
}

// ---- transform -------------------------------------------------------------------------------

pub const POS_X: P = P::new("t.x", "Position X", -960., 960., 0., 0, " px");
pub const POS_Y: P = P::new("t.y", "Position Y", -540., 540., 0., 0, " px");
pub const SCALE: P = P::new("t.scale", "Scale", 0., 400., 100., 0, "%");
pub const ROTATION: P = P::new("t.rot", "Rotation", -360., 360., 0., 0, "\u{00B0}");
pub const OPACITY: P = P::new("t.op", "Opacity", 0., 100., 100., 0, "%");

/// Left, right, top, bottom in pixels of the 1920x1080 canvas (the shader clamps to 45 %).
pub const CROP: [P; 4] = [
    P::new("cr.l", "Left", 0., 864., 0., 0, ""),
    P::new("cr.r", "Right", 0., 864., 0., 0, ""),
    P::new("cr.t", "Top", 0., 486., 0., 0, ""),
    P::new("cr.b", "Bottom", 0., 486., 0., 0, ""),
];
/// Vertical corner offsets in pixels: top-left, top-right, bottom-left, bottom-right.
pub const DISTORT: [P; 4] = [
    P::new("ds.tl", "TL", -540., 540., 0., 0, ""),
    P::new("ds.tr", "TR", -540., 540., 0., 0, ""),
    P::new("ds.bl", "BL", -540., 540., 0., 0, ""),
    P::new("ds.br", "BR", -540., 540., 0., 0, ""),
];

/// Properties that can be keyframed: the control, the schema paths it drives and its graph colour.
pub struct KfProp { pub kf: &'static str, pub label: &'static str, pub p: P, pub paths: &'static [&'static str], pub color: (u8, u8, u8) }
pub static KF_PROPS: [KfProp; 5] = [
    KfProp { kf: "kf.x", label: "Position X", p: POS_X, paths: &["transform.position.x"], color: (255, 110, 110) },
    KfProp { kf: "kf.y", label: "Position Y", p: POS_Y, paths: &["transform.position.y"], color: (100, 220, 140) },
    KfProp { kf: "kf.scale", label: "Scale", p: SCALE, paths: &["transform.scale.w", "transform.scale.h"], color: (120, 160, 255) },
    KfProp { kf: "kf.rot", label: "Rotation", p: ROTATION, paths: &["transform.rotation"], color: (250, 190, 80) },
    KfProp { kf: "kf.op", label: "Opacity", p: OPACITY, paths: &["transform.opacity"], color: (190, 130, 250) },
];
pub fn kf_prop(kf: &str) -> Option<&'static KfProp> { KF_PROPS.iter().find(|p| p.kf == kf) }
/// Keyframe tracks a clip can carry.
pub fn kf_keys() -> impl Iterator<Item = &'static str> { KF_PROPS.iter().map(|p| p.kf) }

// ---- colour ----------------------------------------------------------------------------------

const fn s100(key: &'static str, label: &'static str) -> P { P::new(key, label, -100., 100., 0., 1, "") }
pub const LIGHT: [P; 6] = [
    s100("c.exp", "Exposure"), s100("c.con", "Contrast"), s100("c.bri", "Brightness"),
    s100("c.hi", "Highlights"), s100("c.blk", "Black Point"), s100("c.sh", "Shadows"),
];
pub const COLOR: [P; 4] = [s100("c.temp", "Temperature"), s100("c.tint", "Tint"), s100("c.sat", "Saturation"), s100("c.vib", "Vibrance")];

pub struct Wheel { pub name: &'static str, pub x: &'static str, pub y: &'static str, pub luma: P }
pub static WHEELS: [Wheel; 4] = [
    Wheel { name: "Shadows", x: "w.lx", y: "w.ly", luma: P::new("w.ll", "Luma", -100., 100., 0., 0, "") },
    Wheel { name: "Midtones", x: "w.mx", y: "w.my", luma: P::new("w.ml", "Luma", -100., 100., 0., 0, "") },
    Wheel { name: "Highlights", x: "w.hx", y: "w.hy", luma: P::new("w.hl", "Luma", -100., 100., 0., 0, "") },
    Wheel { name: "Master", x: "w.ox", y: "w.oy", luma: P::new("w.ol", "Luma", -100., 100., 0., 0, "") },
];

/// HSL mixer: "all colours" then red, orange, yellow, green, cyan, blue, purple, magenta.
pub const HSL_KEYS: [[&str; 3]; 9] = [
    ["hsl0.h", "hsl0.s", "hsl0.l"], ["hsl1.h", "hsl1.s", "hsl1.l"], ["hsl2.h", "hsl2.s", "hsl2.l"],
    ["hsl3.h", "hsl3.s", "hsl3.l"], ["hsl4.h", "hsl4.s", "hsl4.l"], ["hsl5.h", "hsl5.s", "hsl5.l"],
    ["hsl6.h", "hsl6.s", "hsl6.l"], ["hsl7.h", "hsl7.s", "hsl7.l"], ["hsl8.h", "hsl8.s", "hsl8.l"],
];
/// Hue / saturation / lightness control of band `band` (0 = all colours).
pub fn hsl_p(band: usize, part: usize) -> P {
    let key = HSL_KEYS[band.min(8)][part.min(2)];
    match part {
        0 => P::new(key, "Hue", -180., 180., 0., 0, "\u{00B0}"),
        1 => P::new(key, "Saturation", -100., 100., 0., 0, ""),
        _ => P::new(key, "Lightness", -100., 100., 0., 0, ""),
    }
}

/// Filters: Stella's presets (`props.effects.preset`), with an intensity.
pub const FILTERS: [(&str, &str); 12] = [
    ("none", "None"), ("vivid", "Vivid"), ("noir", "Noir"), ("fade", "Fade"), ("warm", "Warm"), ("cool", "Cool"),
    ("cinema", "Cinema"), ("retro", "Retro"), ("teal_orange", "Teal & Orange"), ("sepia", "Sepia"),
    ("bleach", "Bleach"), ("pastel", "Pastel"),
];
pub const FILTER_KEY: &str = "f.id";
pub const FILTER_INTENSITY: P = P::new("f.int", "Intensity", 0., 100., 100., 0, "%");

pub const LEVELS: [P; 3] = [
    P::new("lv.black", "Black", 0., 255., 0., 0, ""),
    P::new("lv.gamma", "Gamma", 0.1, 3., 1., 2, ""),
    P::new("lv.white", "White", 0., 255., 255., 0, ""),
];

/// Curves: 0 = RGB (master), 1 = red, 2 = green, 3 = blue. Up to 8 points each, stored as plain
/// controls so a clip's curves travel with its other values.
pub const CURVE_MAX: usize = 8;
macro_rules! curve_keys {
    ($c:literal) => {[
        concat!("cv", $c, ".n"),
        concat!("cv", $c, ".0x"), concat!("cv", $c, ".0y"), concat!("cv", $c, ".1x"), concat!("cv", $c, ".1y"),
        concat!("cv", $c, ".2x"), concat!("cv", $c, ".2y"), concat!("cv", $c, ".3x"), concat!("cv", $c, ".3y"),
        concat!("cv", $c, ".4x"), concat!("cv", $c, ".4y"), concat!("cv", $c, ".5x"), concat!("cv", $c, ".5y"),
        concat!("cv", $c, ".6x"), concat!("cv", $c, ".6y"), concat!("cv", $c, ".7x"), concat!("cv", $c, ".7y"),
    ]};
}
pub const CURVE_KEYS: [[&str; 1 + 2 * CURVE_MAX]; 4] = [curve_keys!("m"), curve_keys!("r"), curve_keys!("g"), curve_keys!("b")];
pub const CURVE_NAMES: [&str; 4] = ["master", "red", "green", "blue"];

/// Control points (x, y in 0..1, sorted by x) of one channel's curve.
pub fn curve_points(get: Get, ch: usize) -> Vec<(f32, f32)> {
    let k = &CURVE_KEYS[ch.min(3)];
    let n = (get(k[0], 2.).round() as usize).clamp(2, CURVE_MAX);
    (0..n).map(|i| {
        let t = i as f32 / (n - 1) as f32;
        (get(k[1 + 2 * i], t).clamp(0., 1.), get(k[2 + 2 * i], t).clamp(0., 1.))
    }).collect()
}
/// Writes a channel's curve back (points are sorted by x first).
pub fn set_curve(vals: &mut std::collections::HashMap<&'static str, f32>, ch: usize, pts: &[(f32, f32)]) {
    let k = &CURVE_KEYS[ch.min(3)];
    let mut pts = pts.to_vec();
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    pts.truncate(CURVE_MAX);
    vals.insert(k[0], pts.len().max(2) as f32);
    for (i, (x, y)) in pts.iter().enumerate() { vals.insert(k[1 + 2 * i], *x); vals.insert(k[2 + 2 * i], *y); }
}
pub fn curve_is_identity(pts: &[(f32, f32)]) -> bool { pts.iter().all(|(x, y)| (x - y).abs() < 0.002) }

// ---- effects ---------------------------------------------------------------------------------

/// One effect of Stella's catalogue (`props.effects.<id>`).
pub struct Fx {
    pub id: &'static str,
    pub name: &'static str,
    /// 1 blur & detail, 2 light, 3 stylise.
    pub cat: u8,
    /// Applied / bypassed.
    pub on: &'static str,
    pub off: &'static str,
    /// Mode chips (key + names), if the effect has modes.
    pub mode: Option<(&'static str, &'static [&'static str])>,
    pub params: &'static [P],
}
pub const FX_CATS: [&str; 4] = ["All", "Blur", "Light", "Stylize"];
pub static FX: [Fx; 16] = [
    Fx { id: "blur", name: "Blur", cat: 1, on: "fx.blur.on", off: "fx.blur.off", mode: Some(("fx.blur.mode", &["Gaussian", "Motion", "Zoom"])), params: &[
        P::new("fx.blur.amount", "Amount", 0., 100., 25., 0, "%"),
        P::new("fx.blur.angle", "Angle", -180., 180., 0., 0, "\u{00B0}").only(0b010),
    ] },
    Fx { id: "sharpen", name: "Sharpen", cat: 1, on: "fx.sharpen.on", off: "fx.sharpen.off", mode: None, params: &[
        P::new("fx.sharpen.amount", "Amount", 0., 100., 45., 0, "%"),
        P::new("fx.sharpen.radius", "Radius", 1., 23., 5., 0, " px"),
        P::new("fx.sharpen.threshold", "Threshold", 0., 100., 10., 0, "%"),
    ] },
    Fx { id: "pixelate", name: "Pixelate", cat: 1, on: "fx.pixelate.on", off: "fx.pixelate.off", mode: None, params: &[
        P::new("fx.pixelate.size", "Size", 1., 80., 12., 0, " px"),
        P::new("fx.pixelate.blend", "Blend", 0., 100., 100., 0, "%"),
    ] },
    Fx { id: "vignette", name: "Vignette", cat: 2, on: "fx.vignette.on", off: "fx.vignette.off", mode: None, params: &[
        P::new("fx.vignette.amount", "Amount", 0., 100., 40., 0, "%"),
        P::new("fx.vignette.midpoint", "Midpoint", 0., 100., 50., 0, "%"),
        P::new("fx.vignette.feather", "Feather", 0., 100., 50., 0, "%"),
        P::new("fx.vignette.roundness", "Roundness", -100., 100., 0., 0, "%"),
    ] },
    Fx { id: "halation", name: "Halation", cat: 2, on: "fx.halation.on", off: "fx.halation.off", mode: None, params: &[
        P::new("fx.halation.amount", "Amount", 0., 100., 55., 0, "%"),
        P::new("fx.halation.radius", "Radius", 1., 64., 18., 0, " px"),
        P::new("fx.halation.threshold", "Threshold", 0., 100., 68., 0, "%"),
        P::new("fx.halation.warmth", "Warmth", 0., 100., 80., 0, "%"),
    ] },
    Fx { id: "filmBurn", name: "Film Burn", cat: 2, on: "fx.filmBurn.on", off: "fx.filmBurn.off", mode: None, params: &[
        P::new("fx.filmBurn.amount", "Amount", 0., 100., 42., 0, "%"),
        P::new("fx.filmBurn.warmth", "Warmth", 0., 100., 70., 0, "%"),
        P::new("fx.filmBurn.edge", "Edge", 0., 100., 38., 0, "%"),
        P::new("fx.filmBurn.flicker", "Flicker", 0., 100., 12., 0, "%"),
    ] },
    Fx { id: "lightLeak", name: "Light Leak", cat: 2, on: "fx.lightLeak.on", off: "fx.lightLeak.off", mode: None, params: &[
        P::new("fx.lightLeak.amount", "Amount", 0., 100., 40., 0, "%"),
        P::new("fx.lightLeak.warmth", "Warmth", 0., 100., 70., 0, "%"),
        P::new("fx.lightLeak.position", "Position", 0., 100., 35., 0, "%"),
    ] },
    Fx { id: "grain", name: "Grain", cat: 3, on: "fx.grain.on", off: "fx.grain.off", mode: None, params: &[
        P::new("fx.grain.amount", "Amount", 0., 100., 35., 0, "%"),
        P::new("fx.grain.size", "Size", 1., 100., 30., 0, ""),
        P::new("fx.grain.roughness", "Roughness", 0., 100., 50., 0, "%"),
    ] },
    Fx { id: "chromatic", name: "Chromatic", cat: 3, on: "fx.chromatic.on", off: "fx.chromatic.off", mode: None, params: &[
        P::new("fx.chromatic.amount", "Amount", 0., 100., 30., 0, "%"),
        P::new("fx.chromatic.angle", "Angle", -180., 180., 0., 0, "\u{00B0}"),
        P::new("fx.chromatic.offset", "Offset", -30., 30., 0., 1, " px"),
    ] },
    Fx { id: "scanlines", name: "Scanlines", cat: 3, on: "fx.scanlines.on", off: "fx.scanlines.off", mode: None, params: &[
        P::new("fx.scanlines.spacing", "Spacing", 1., 20., 4., 0, " px"),
        P::new("fx.scanlines.amount", "Amount", 0., 100., 32., 0, "%"),
    ] },
    Fx { id: "shake", name: "Camera Shake", cat: 3, on: "fx.shake.on", off: "fx.shake.off", mode: None, params: &[
        P::new("fx.shake.amount", "Amount", 0., 100., 18., 0, "%"),
        P::new("fx.shake.frequency", "Frequency", 0.5, 30., 8., 1, " Hz"),
        P::new("fx.shake.smoothness", "Smoothness", 0., 100., 35., 0, "%"),
    ] },
    Fx { id: "halftone", name: "Halftone", cat: 3, on: "fx.halftone.on", off: "fx.halftone.off", mode: None, params: &[
        P::new("fx.halftone.size", "Size", 1., 24., 5., 0, " px"),
        P::new("fx.halftone.angle", "Angle", -180., 180., 45., 0, "\u{00B0}"),
        P::new("fx.halftone.contrast", "Contrast", 0., 100., 48., 0, "%"),
        P::new("fx.halftone.roundness", "Roundness", 0., 100., 100., 0, "%"),
    ] },
    Fx { id: "posterize", name: "Posterize", cat: 3, on: "fx.posterize.on", off: "fx.posterize.off", mode: None, params: &[
        P::new("fx.posterize.levels", "Levels", 2., 16., 6., 0, ""),
        P::new("fx.posterize.blend", "Blend", 0., 100., 100., 0, "%"),
    ] },
    Fx { id: "mirror", name: "Mirror", cat: 3, on: "fx.mirror.on", off: "fx.mirror.off", mode: None, params: &[] },
    Fx { id: "sineWaves", name: "Sine Waves", cat: 3, on: "fx.sineWaves.on", off: "fx.sineWaves.off", mode: None, params: &[
        P::new("fx.sineWaves.amount", "Amount", 0., 100., 12., 0, " px"),
        P::new("fx.sineWaves.frequency", "Frequency", 1., 24., 3.5, 1, ""),
        P::new("fx.sineWaves.speed", "Speed", 0., 10., 1.2, 1, " Hz"),
    ] },
    Fx { id: "crt", name: "CRT", cat: 3, on: "fx.crt.on", off: "fx.crt.off", mode: None, params: &[
        P::new("fx.crt.amount", "Amount", 0., 100., 72., 0, "%"),
        P::new("fx.crt.spacing", "Line Spacing", 1., 24., 4., 0, " px"),
        P::new("fx.crt.curvature", "Curvature", 0., 100., 30., 0, "%"),
        P::new("fx.crt.hue", "Tint Hue", 0., 360., 265., 0, "\u{00B0}"),
    ] },
];

impl Fx {
    pub fn applied(&self, get: Get) -> bool { get(self.on, 0.) > 0.5 }
    pub fn bypassed(&self, get: Get) -> bool { get(self.off, 0.) > 0.5 }
    pub fn mode_index(&self, get: Get) -> usize {
        self.mode.map_or(0, |(k, names)| (get(k, 0.).round() as usize).min(names.len() - 1))
    }
}

// ---- sound -----------------------------------------------------------------------------------

pub const VOLUME: P = P::new("s.vol", "Volume", -60., 12., 0., 1, " dB");
pub const PAN: P = P::new("s.pan", "Pan", -100., 100., 0., 0, "");
pub const FADE_IN: P = P::new("s.fin", "Fade In", 0., 10., 0., 1, " s");
pub const FADE_OUT: P = P::new("s.fout", "Fade Out", 0., 10., 0., 1, " s");
/// Equalizer bands and their centre frequencies in Hz.
pub const EQ: [(P, f32); 5] = [
    (P::new("s.eq0", "60 Hz", -12., 12., 0., 1, " dB"), 60.),
    (P::new("s.eq1", "250 Hz", -12., 12., 0., 1, " dB"), 250.),
    (P::new("s.eq2", "1 kHz", -12., 12., 0., 1, " dB"), 1000.),
    (P::new("s.eq3", "4 kHz", -12., 12., 0., 1, " dB"), 4000.),
    (P::new("s.eq4", "12 kHz", -12., 12., 0., 1, " dB"), 12000.),
];
pub const SOUND_TOGGLES: [(&str, &str); 3] = [("s.nr", "Noise reduction"), ("s.ve", "Voice enhance"), ("s.nm", "Normalize")];
pub const MUTE: &str = "s.mute";
/// Every control that changes how a clip sounds.
pub const SOUND_KEYS: [&str; 13] = [
    VOLUME.key, PAN.key, FADE_IN.key, FADE_OUT.key, MUTE,
    EQ[0].0.key, EQ[1].0.key, EQ[2].0.key, EQ[3].0.key, EQ[4].0.key,
    "s.nr", "s.ve", "s.nm",
];

// ---- text ------------------------------------------------------------------------------------

pub const TEXT_SIZE: P = P::new("x.size", "Size", 8., 300., 64., 0, " pt");
pub const TEXT_OPACITY: P = P::new("x.op", "Opacity", 0., 100., 100., 0, "%");
pub const TEXT_SPACING: P = P::new("x.sp", "Spacing", -10., 50., 0., 0, " px");
pub const TEXT_LINE: P = P::new("x.lh", "Line height", 50., 200., 100., 0, "%");
pub const TEXT_RGB: [P; 3] = [
    P::new("x.cr", "R", 0., 255., 255., 0, ""), P::new("x.cg", "G", 0., 255., 255., 0, ""), P::new("x.cb", "B", 0., 255., 255., 0, ""),
];
/// Bold, italic, underline, outline, shadow, background, and whether each is on for a new title.
pub const TEXT_FLAGS: [&str; 6] = ["t.b", "t.i", "t.u", "t.outline", "t.shadow", "t.bg"];
pub const TEXT_FLAG_DEFAULTS: [bool; 6] = [true, false, false, false, true, false];
/// Alignment: 0 left, 1 centre, 2 right (centre for a new title).
pub const TEXT_ALIGN: &str = "t.al";

/// Every control that is stored per clip.
pub fn look_keys() -> &'static [&'static str] {
    static KEYS: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    KEYS.get_or_init(build_look_keys)
}

fn build_look_keys() -> Vec<&'static str> {
    let mut k: Vec<&'static str> = vec![POS_X.key, POS_Y.key, SCALE.key, ROTATION.key, OPACITY.key];
    k.extend(CROP.iter().chain(DISTORT.iter()).map(|p| p.key));
    k.extend(LIGHT.iter().chain(COLOR.iter()).map(|p| p.key));
    for w in &WHEELS { k.extend([w.x, w.y, w.luma.key]); }
    k.extend(HSL_KEYS.iter().flatten());
    k.extend([FILTER_KEY, FILTER_INTENSITY.key]);
    k.extend(LEVELS.iter().map(|p| p.key));
    k.extend(CURVE_KEYS.iter().flatten());
    for fx in &FX {
        k.extend([fx.on, fx.off]);
        if let Some((m, _)) = fx.mode { k.push(m); }
        k.extend(fx.params.iter().map(|p| p.key));
    }
    k.extend([VOLUME.key, PAN.key, FADE_IN.key, FADE_OUT.key, MUTE]);
    k.extend(EQ.iter().map(|(p, _)| p.key));
    k.extend(SOUND_TOGGLES.iter().map(|t| t.0));
    k.extend([TEXT_SIZE.key, TEXT_OPACITY.key, TEXT_SPACING.key, TEXT_LINE.key, TEXT_ALIGN]);
    k.extend(TEXT_RGB.iter().map(|p| p.key));
    k.extend(TEXT_FLAGS);
    k
}

// ---- values -> Stella's property schema ------------------------------------------------------

/// The `props` tree of one clip, in the schema `gpu/params.rs` reads.
pub fn props_from_vals(get: Get) -> Value {
    let r = |p: &P| p.val(get) as f64;
    let luma = |w: &Wheel| w.luma.val(get) as f64;
    let (ls, lm, lh, lo) = (luma(&WHEELS[0]), luma(&WHEELS[1]), luma(&WHEELS[2]), luma(&WHEELS[3]));
    let mut v = json!({
        "transform": {
            "scale": { "w": r(&SCALE), "h": r(&SCALE) },
            "rotation": r(&ROTATION),
            "opacity": r(&OPACITY),
            "position": { "x": r(&POS_X), "y": r(&POS_Y) },
            "crop": { "left": r(&CROP[0]), "right": r(&CROP[1]), "top": r(&CROP[2]), "bottom": r(&CROP[3]) },
            "distort": { "tl": r(&DISTORT[0]), "tr": r(&DISTORT[1]), "bl": r(&DISTORT[2]), "br": r(&DISTORT[3]) },
        },
        "colors": {
            "light": {
                "exposure": r(&LIGHT[0]), "contrast": r(&LIGHT[1]), "brightness": r(&LIGHT[2]),
                "highlights": r(&LIGHT[3]), "blacks": r(&LIGHT[4]), "shadows": r(&LIGHT[5]),
            },
            "color": { "temperature": r(&COLOR[0]), "saturation": r(&COLOR[2]), "vibrance": r(&COLOR[3]) },
        },
    });
    v["colors"]["hsl"] = hsl_from_vals(get);
    v["colors"]["grading"] = grading_from_vals(get, r(&COLOR[1]) / 100., [ls, lm, lh], lo);
    if let Some(l) = levels_from_vals(get) { v["colors"]["levels"] = l; }
    if let Some(c) = curves_from_vals(get) { v["colors"]["curves"] = c; }
    v["effects"] = effects_from_vals(get);
    v["text"] = text_from_vals(get);
    v
}

/// `props.text`: how a title clip looks (the words and the font live on the clip itself).
fn text_from_vals(get: Get) -> Value {
    let flag = |i: usize| get(TEXT_FLAGS[i], if TEXT_FLAG_DEFAULTS[i] { 1. } else { 0. }) > 0.5;
    json!({
        "size": TEXT_SIZE.val(get), "opacity": TEXT_OPACITY.val(get), "spacing": TEXT_SPACING.val(get), "lineHeight": TEXT_LINE.val(get),
        "color": [TEXT_RGB[0].val(get).round(), TEXT_RGB[1].val(get).round(), TEXT_RGB[2].val(get).round()],
        "bold": flag(0), "italic": flag(1), "underline": flag(2), "outline": flag(3), "shadow": flag(4), "background": flag(5),
        "align": get(TEXT_ALIGN, 1.).round().clamp(0., 2.) as i64,
    })
}

/// `props.colors.hsl.<band>`: hue in degrees, saturation / lightness in -100..100.
fn hsl_from_vals(get: Get) -> Value {
    let mut bands = serde_json::Map::new();
    for band in 0..9 {
        let (h, s, l) = (hsl_p(band, 0), hsl_p(band, 1), hsl_p(band, 2));
        bands.insert(band.to_string(), json!({ "hue": h.val(get), "saturation": s.val(get), "lightness": l.val(get) }));
    }
    Value::Object(bands)
}

/// `props.colors.grading.{shadows,tint,highlights}` = {hue deg, amount 0..100, luma -100..100}.
/// "tint" is Stella's name for the midtone band. The master wheel and the Tint slider
/// (green <-> magenta) are folded into all three bands as extra vectors on the same wheel plane.
fn grading_from_vals(get: Get, tint: f64, luma: [f64; 3], master_luma: f64) -> Value {
    let wheel = |w: &Wheel| (get(w.x, 0.) as f64, get(w.y, 0.) as f64);
    let master = wheel(&WHEELS[3]);
    // direction on the UI wheel for a hue in degrees (UI wheel hue = atan2(y, x) + 100 degrees)
    let toward = |hue_deg: f64, amount: f64| { let a = (hue_deg - 100.).to_radians(); (a.cos() * amount, a.sin() * amount) };
    let tint_vec = if tint >= 0. { toward(300., tint * 0.5) } else { toward(120., -tint * 0.5) };
    let band = |w: &Wheel, l: f64| {
        let (x, y) = wheel(w);
        let (x, y) = (x + master.0 + tint_vec.0, y + master.1 + tint_vec.1);
        let amount = (x.hypot(y).min(1.) * 100.).round();
        let hue = (y.atan2(x).to_degrees() + 100.).rem_euclid(360.);
        json!({ "hue": hue, "amount": amount, "luma": (l + master_luma).clamp(-100., 100.) })
    };
    json!({ "shadows": band(&WHEELS[0], luma[0]), "tint": band(&WHEELS[1], luma[1]), "highlights": band(&WHEELS[2], luma[2]) })
}

fn levels_from_vals(get: Get) -> Option<Value> {
    let (b, g, w) = (LEVELS[0].val(get), LEVELS[1].val(get), LEVELS[2].val(get));
    if b.abs() < 0.5 && (g - 1.).abs() < 0.005 && (w - 255.).abs() < 0.5 { return None; }
    Some(json!({ "black": b, "gamma": g, "white": w }))
}

fn curves_from_vals(get: Get) -> Option<Value> {
    let mut out = serde_json::Map::new();
    for (ch, name) in CURVE_NAMES.iter().enumerate() {
        let pts = curve_points(get, ch);
        if !curve_is_identity(&pts) { out.insert((*name).into(), json!(pts.iter().map(|(x, y)| [*x, *y]).collect::<Vec<_>>())); }
    }
    (!out.is_empty()).then(|| Value::Object(out))
}

/// `props.effects.*`: every applied, not bypassed effect with its parameters in real units, and the filter.
fn effects_from_vals(get: Get) -> Value {
    let mut fx = serde_json::Map::new();
    for e in &FX {
        if !e.applied(get) || e.bypassed(get) { continue; }
        let mut o = serde_json::Map::new();
        o.insert("enabled".into(), json!(true));
        if let Some((_, names)) = e.mode { o.insert("mode".into(), json!(names[e.mode_index(get)].to_lowercase())); }
        for p in e.params { o.insert(p.json().into(), json!(p.val(get))); }
        fx.insert(e.id.into(), Value::Object(o));
    }
    let id = (get(FILTER_KEY, 0.).round() as usize).min(FILTERS.len() - 1);
    if id > 0 { fx.insert("preset".into(), json!({ "id": FILTERS[id].0, "intensity": FILTER_INTENSITY.val(get) })); }
    Value::Object(fx)
}

// ---- keyframes -------------------------------------------------------------------------------

/// One keyframed inspector property: key name, its keys `(time, normalised value)` and easing preset.
pub type KeyTrack<'a> = (&'a str, &'a [(f32, f32)], usize);

/// Candela's easing presets as Stella cubic-bezier curves (None = linear).
fn preset_curve(preset: usize) -> Option<[f64; 4]> {
    match preset {
        1 => Some([0.32, 0.0, 0.67, 0.0]),  // ease in
        2 => Some([0.33, 1.0, 0.68, 1.0]),  // ease out
        3 => Some([0.42, 0.0, 0.58, 1.0]),  // ease in out
        _ => None,                          // linear; hold is built from an extra key
    }
}

/// Builds Stella's keyframe list (`properties` form, one entry per key and
/// property so every property keeps its own easing).
pub fn keyframes_from_tracks(tracks: &[KeyTrack]) -> Value {
    let mut frames = Vec::<Value>::new();
    for (name, keys, preset) in tracks {
        let Some(prop) = kf_prop(name) else { continue };
        let at = |value: f32| -> Vec<Value> { prop.paths.iter().map(|p| json!({ "path": p, "value": prop.p.real(value) as f64 })).collect() };
        let mut sorted = keys.to_vec();
        sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (i, (time, value)) in sorted.iter().enumerate() {
            let mut frame = json!({ "time": *time as f64, "properties": at(*value) });
            if let Some(curve) = preset_curve(*preset) { frame["curve"] = json!(curve); }
            frames.push(frame);
            // Hold: stay on this value until just before the next key.
            if *preset == 4 {
                if let Some((next, _)) = sorted.get(i + 1) {
                    let t = (*next as f64 - 0.0005).max(*time as f64 + 0.0001);
                    frames.push(json!({ "time": t, "properties": at(*value) }));
                }
            }
        }
    }
    Value::Array(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::LayerUniforms;

    fn uniforms(over: &[(&str, f32)]) -> LayerUniforms {
        let over: std::collections::HashMap<&str, f32> = over.iter().copied().collect();
        let get = |k: &str, d: f32| *over.get(k).unwrap_or(&d);
        LayerUniforms::from_props(&props_from_vals(&get), 0.5)
    }
    fn same(a: &LayerUniforms, b: &LayerUniforms) -> bool { bytemuck::bytes_of(a) == bytemuck::bytes_of(b) }

    #[test]
    fn neutral_values_leave_the_picture_untouched() {
        let base = LayerUniforms::from_props(&Value::Null, 0.5);
        assert!(same(&uniforms(&[]), &base), "default inspector values must equal an untouched clip");
    }

    #[test]
    fn keys_are_unique() {
        let mut k = look_keys().to_vec();
        let n = k.len();
        k.sort_unstable();
        k.dedup();
        assert_eq!(k.len(), n, "duplicate inspector key");
    }

    #[test]
    fn every_effect_is_wired_to_the_shader() {
        let base = uniforms(&[]);
        for fx in &FX {
            let on = uniforms(&[(fx.on, 1.)]);
            assert!(!same(&on, &base), "applying {} changes nothing", fx.name);
            let bypass = uniforms(&[(fx.on, 1.), (fx.off, 1.)]);
            assert!(same(&bypass, &base), "bypassed {} still changes the picture", fx.name);
        }
    }

    #[test]
    fn every_effect_parameter_reaches_the_shader() {
        // CRT spacing/curvature, mirror etc. are checked against the rendered output by the GPU harness;
        // here every parameter must at least change the uniforms between its two extremes.
        for fx in &FX {
            let modes = fx.mode.map_or(1, |(_, n)| n.len());
            for p in fx.params {
                let mut moved = false;
                for m in 0..modes {
                    if p.modes != 0 && p.modes & (1 << m) == 0 { continue; }
                    let mut lo = vec![(fx.on, 1.), (p.key, 0.)];
                    let mut hi = vec![(fx.on, 1.), (p.key, 1.)];
                    // a hue wraps round, so its two ends are the same colour: compare the middle too
                    let mut mid = vec![(fx.on, 1.), (p.key, 0.5)];
                    if let Some((mk, _)) = fx.mode { for v in [&mut lo, &mut hi, &mut mid] { v.push((mk, m as f32)); } }
                    let l = uniforms(&lo);
                    if !same(&l, &uniforms(&hi)) || !same(&l, &uniforms(&mid)) { moved = true; }
                }
                assert!(moved, "{} / {} does not change the shader inputs", fx.name, p.label);
            }
        }
    }

    #[test]
    fn colour_and_transform_controls_reach_the_shader() {
        let base = uniforms(&[]);
        for p in [POS_X, POS_Y, SCALE, ROTATION, OPACITY].iter().chain(CROP.iter()).chain(DISTORT.iter())
            .chain(LIGHT.iter()).chain(COLOR.iter()).chain(LEVELS.iter()) {
            let moved = [0., 1.].iter().any(|n| !same(&uniforms(&[(p.key, *n)]), &base));
            assert!(moved, "{} does not change the shader inputs", p.label);
        }
        for w in &WHEELS {
            assert!(!same(&uniforms(&[(w.x, 0.8)]), &base), "{} wheel x", w.name);
            assert!(!same(&uniforms(&[(w.luma.key, 1.)]), &base), "{} luma", w.name);
        }
        for band in 0..9 { for part in 0..3 {
            let p = hsl_p(band, part);
            assert!(!same(&uniforms(&[(p.key, 1.)]), &base), "hsl {band} {part}");
        } }
        assert!(!same(&uniforms(&[(FILTER_KEY, 2.)]), &base), "filter");
    }

    #[test]
    fn every_text_control_reaches_the_title_renderer() {
        let spec = |over: &[(&str, f32)]| {
            let over: std::collections::HashMap<&str, f32> = over.iter().copied().collect();
            let get = |k: &str, d: f32| *over.get(k).unwrap_or(&d);
            crate::text::Spec::from_json(&json!({ "content": "Hi", "font": "Default" }), &props_from_vals(&get)["text"])
        };
        let base = spec(&[]);
        for p in [TEXT_SIZE, TEXT_OPACITY, TEXT_SPACING, TEXT_LINE].iter().chain(TEXT_RGB.iter()) {
            assert!(spec(&[(p.key, 0.)]) != base || spec(&[(p.key, 1.)]) != base, "{} does not change the title", p.label);
        }
        for (i, k) in TEXT_FLAGS.iter().enumerate() {
            let flipped = if TEXT_FLAG_DEFAULTS[i] { 0. } else { 1. };
            assert!(spec(&[(k, flipped)]) != base, "{k} does not change the title");
        }
        assert!(spec(&[(TEXT_ALIGN, 0.)]) != base && spec(&[(TEXT_ALIGN, 2.)]) != base, "alignment does not change the title");
    }

    #[test]
    fn curves_reach_the_shader() {
        let base = uniforms(&[]);
        for ch in 0..4 {
            let k = &CURVE_KEYS[ch];
            let u = uniforms(&[(k[0], 3.), (k[1], 0.), (k[2], 0.), (k[3], 0.5), (k[4], 0.7), (k[5], 1.), (k[6], 1.)]);
            assert!(!same(&u, &base), "curve channel {ch}");
        }
    }
}
