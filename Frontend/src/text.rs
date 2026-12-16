//! Title clips. The text is rasterised on the CPU into a canvas-sized, straight-alpha RGBA layer
//! and then goes through the GPU compositor like any other picture, so position, scale,
//! rotation, opacity, colour grading and effects all work on titles too.
//!
//! Layout: word wrap at 90 % of the canvas width, left / centre / right alignment, letter
//! spacing, line height, bold and italic (the font's own styles where the system has them,
//! synthesised otherwise), underline, outline, drop shadow and a rounded background plate.
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::Value;

/// Everything that decides how a title looks. Sizes are for a 1080-line canvas.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub content: String,
    pub font: String,
    pub size: f32,
    pub color: [u8; 3],
    /// 0..1
    pub opacity: f32,
    /// Extra space after every glyph.
    pub spacing: f32,
    /// Line distance as a multiple of the font's own.
    pub line_height: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub outline: bool,
    pub shadow: bool,
    pub background: bool,
    /// 0 left, 1 centre, 2 right.
    pub align: u8,
}

impl Spec {
    /// `text` is the clip's `extra["text"]` (content and font), `style` is `props["text"]`.
    pub fn from_json(text: &Value, style: &Value) -> Spec {
        let f = |k: &str, d: f64| style[k].as_f64().unwrap_or(d) as f32;
        let b = |k: &str, d: bool| style[k].as_bool().unwrap_or(d);
        let c = |i: usize| style["color"][i].as_f64().unwrap_or(255.).clamp(0., 255.).round() as u8;
        Spec {
            content: text["content"].as_str().unwrap_or("").chars().take(2000).collect(),
            font: text["font"].as_str().map(str::to_owned).unwrap_or_else(default_font),
            size: f("size", 64.).clamp(4., 600.),
            color: [c(0), c(1), c(2)],
            opacity: (f("opacity", 100.) / 100.).clamp(0., 1.),
            spacing: f("spacing", 0.).clamp(-20., 100.),
            line_height: (f("lineHeight", 100.) / 100.).clamp(0.3, 4.),
            bold: b("bold", true),
            italic: b("italic", false),
            underline: b("underline", false),
            outline: b("outline", false),
            shadow: b("shadow", true),
            background: b("background", false),
            align: style["align"].as_u64().unwrap_or(1).min(2) as u8,
        }
    }

    fn key(&self) -> u64 {
        let mut h = DefaultHasher::new();
        (&self.content, &self.font, self.size.to_bits(), self.color, self.opacity.to_bits(), self.spacing.to_bits(), self.line_height.to_bits()).hash(&mut h);
        (self.bold, self.italic, self.underline, self.outline, self.shadow, self.background, self.align).hash(&mut h);
        h.finish()
    }
}

// ---- fonts --------------------------------------------------------------------------------------

/// Display name and the file names of the regular, bold, italic and bold-italic faces.
const FONTS: &[(&str, [&str; 4])] = &[
    ("Segoe UI", ["segoeui.ttf", "segoeuib.ttf", "segoeuii.ttf", "segoeuiz.ttf"]),
    ("Arial", ["arial.ttf", "arialbd.ttf", "ariali.ttf", "arialbi.ttf"]),
    ("Calibri", ["calibri.ttf", "calibrib.ttf", "calibrii.ttf", "calibriz.ttf"]),
    ("Verdana", ["verdana.ttf", "verdanab.ttf", "verdanai.ttf", "verdanaz.ttf"]),
    ("Tahoma", ["tahoma.ttf", "tahomabd.ttf", "tahoma.ttf", "tahomabd.ttf"]),
    ("Trebuchet MS", ["trebuc.ttf", "trebucbd.ttf", "trebucit.ttf", "trebucbi.ttf"]),
    ("Georgia", ["georgia.ttf", "georgiab.ttf", "georgiai.ttf", "georgiaz.ttf"]),
    ("Times New Roman", ["times.ttf", "timesbd.ttf", "timesi.ttf", "timesbi.ttf"]),
    ("Courier New", ["cour.ttf", "courbd.ttf", "couri.ttf", "courbi.ttf"]),
    ("Consolas", ["consola.ttf", "consolab.ttf", "consolai.ttf", "consolaz.ttf"]),
    ("Impact", ["impact.ttf", "impact.ttf", "impact.ttf", "impact.ttf"]),
    ("Comic Sans MS", ["comic.ttf", "comicbd.ttf", "comici.ttf", "comicz.ttf"]),
    ("DejaVu Sans", ["DejaVuSans.ttf", "DejaVuSans-Bold.ttf", "DejaVuSans-Oblique.ttf", "DejaVuSans-BoldOblique.ttf"]),
    ("DejaVu Serif", ["DejaVuSerif.ttf", "DejaVuSerif-Bold.ttf", "DejaVuSerif-Italic.ttf", "DejaVuSerif-BoldItalic.ttf"]),
    ("Liberation Sans", ["LiberationSans-Regular.ttf", "LiberationSans-Bold.ttf", "LiberationSans-Italic.ttf", "LiberationSans-BoldItalic.ttf"]),
];
/// The font used when a title names none or its font is gone.
pub const BUILTIN: &str = "Default";

fn font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for var in ["SystemRoot", "windir"] { if let Ok(r) = std::env::var(var) { dirs.push(PathBuf::from(r).join("Fonts")); } }
    dirs.push(PathBuf::from("C:\\Windows\\Fonts"));
    dirs.push(PathBuf::from("/Library/Fonts"));
    dirs.push(PathBuf::from("/System/Library/Fonts/Supplemental"));
    for sub in ["truetype/dejavu", "truetype/liberation", "truetype/liberation2", "dejavu", "TTF", "liberation"] { dirs.push(PathBuf::from("/usr/share/fonts").join(sub)); }
    dirs
}
fn find_file(file: &str) -> Option<PathBuf> { font_dirs().into_iter().map(|d| d.join(file)).find(|p| p.is_file()) }

/// Fonts a title can use: the built-in one first, then every listed font that is installed.
pub fn font_names() -> Vec<String> {
    let mut v: Vec<String> = FONTS.iter().filter(|(_, f)| find_file(f[0]).is_some()).map(|(n, _)| (*n).to_owned()).collect();
    v.push(BUILTIN.to_owned());
    v
}
/// New titles use Segoe UI when it is installed, the built-in font otherwise.
pub fn default_font() -> String { font_names().into_iter().next().unwrap_or_else(|| BUILTIN.to_owned()) }

struct Face { font: fontdue::Font, synth_bold: bool, synth_italic: bool }

fn builtin_bytes() -> Vec<u8> {
    let defs = eframe::egui::FontDefinitions::default();
    for key in ["Ubuntu-Light", "Hack"] { if let Some(d) = defs.font_data.get(key) { return d.font.to_vec(); } }
    defs.font_data.values().next().map(|d| d.font.to_vec()).unwrap_or_default()
}

fn load_face(name: &str, bold: bool, italic: bool) -> Option<Arc<Face>> {
    static CACHE: OnceLock<Mutex<HashMap<(String, bool, bool), Option<Arc<Face>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (name.to_owned(), bold, italic);
    if let Some(f) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) { return f.clone(); }
    let face = (|| {
        let settings = fontdue::FontSettings::default();
        if let Some((_, files)) = FONTS.iter().find(|(n, _)| *n == name) {
            // face index: 0 regular, 1 bold, 2 italic, 3 bold italic
            let want = usize::from(bold) + 2 * usize::from(italic);
            let regular = find_file(files[0])?;
            let styled = (want != 0 && files[want] != files[0]).then(|| find_file(files[want])).flatten();
            let (real_bold, real_italic) = match &styled {
                // the styled file only counts for a style when it differs from the face without that style
                Some(_) => (bold && files[want] != files[want & 2], italic && files[want] != files[want & 1]),
                None => (false, false),
            };
            let font = fontdue::Font::from_bytes(std::fs::read(styled.unwrap_or(regular)).ok()?, settings).ok()?;
            return Some(Face { font, synth_bold: bold && !real_bold, synth_italic: italic && !real_italic });
        }
        let font = fontdue::Font::from_bytes(builtin_bytes(), settings).ok()?;
        Some(Face { font, synth_bold: bold, synth_italic: italic })
    })();
    let face = face.map(Arc::new);
    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(key, face.clone());
    face
}

// ---- layout -------------------------------------------------------------------------------------

struct Line { text: Vec<char>, width: f32 }

fn advance(face: &Face, spec: &Spec, px: f32, spacing: f32, a: char, b: Option<char>) -> f32 {
    let mut w = face.font.metrics(a, px).advance_width + spacing;
    if face.synth_bold { w += (px * 0.02).max(0.5); }
    if let Some(b) = b { w += face.font.horizontal_kern(a, b, px).unwrap_or(0.); }
    let _ = spec;
    w
}

fn measure(face: &Face, spec: &Spec, px: f32, spacing: f32, s: &[char]) -> f32 {
    (0..s.len()).map(|i| advance(face, spec, px, spacing, s[i], s.get(i + 1).copied())).sum()
}

/// Splits the text into lines: explicit line breaks, plus word wrap at `max_w`.
fn layout(face: &Face, spec: &Spec, px: f32, spacing: f32, max_w: f32) -> Vec<Line> {
    let mut lines = Vec::new();
    let content = spec.content.replace('\r', "").replace('\t', "    ");
    for para in content.split('\n') {
        let mut cur: Vec<char> = Vec::new();
        for word in para.split(' ') {
            let mut candidate = cur.clone();
            if !candidate.is_empty() { candidate.push(' '); }
            candidate.extend(word.chars());
            if !cur.is_empty() && measure(face, spec, px, spacing, &candidate) > max_w {
                lines.push(Line { width: measure(face, spec, px, spacing, &cur), text: std::mem::take(&mut cur) });
                cur = word.chars().collect();
            } else {
                cur = candidate;
            }
        }
        lines.push(Line { width: measure(face, spec, px, spacing, &cur), text: cur });
        if lines.len() >= 60 { break; }
    }
    lines
}

// ---- drawing ------------------------------------------------------------------------------------

/// A coverage mask (0..1) over a rectangle of the canvas.
struct Mask { w: usize, h: usize, v: Vec<f32> }
impl Mask {
    fn new(w: usize, h: usize) -> Mask { Mask { w, h, v: vec![0.; w * h] } }
    fn at(&self, x: i64, y: i64) -> f32 {
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 { 0. } else { self.v[y as usize * self.w + x as usize] }
    }
    fn put_max(&mut self, x: i64, y: i64, c: f32) {
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 { return; }
        let p = &mut self.v[y as usize * self.w + x as usize];
        if c > *p { *p = c; }
    }
    /// Largest value among the samples `offsets` away: a dilation by the shape of `offsets`.
    fn dilate(&self, offsets: &[(i64, i64)]) -> Mask {
        let mut out = Mask::new(self.w, self.h);
        for y in 0..self.h as i64 {
            for x in 0..self.w as i64 {
                let mut m = 0f32;
                for (dx, dy) in offsets { m = m.max(self.at(x + dx, y + dy)); if m >= 1. { break; } }
                out.v[y as usize * self.w + x as usize] = m;
            }
        }
        out
    }
    fn shifted(&self, dx: i64, dy: i64) -> Mask {
        let mut out = Mask::new(self.w, self.h);
        for y in 0..self.h as i64 { for x in 0..self.w as i64 { out.v[y as usize * self.w + x as usize] = self.at(x - dx, y - dy); } }
        out
    }
    /// Box blur, `passes` times, radius `r`.
    fn blurred(mut self, r: usize, passes: usize) -> Mask {
        if r == 0 { return self; }
        for _ in 0..passes {
            for horizontal in [true, false] {
                let (len, lines) = if horizontal { (self.w, self.h) } else { (self.h, self.w) };
                let mut tmp = vec![0f32; len];
                for l in 0..lines {
                    let idx = |i: usize| if horizontal { l * self.w + i } else { i * self.w + l };
                    let mut sum = 0f32;
                    for i in 0..len.min(r) { sum += self.v[idx(i)]; }
                    for i in 0..len {
                        if i + r < len { sum += self.v[idx(i + r)]; }
                        if i > r { sum -= self.v[idx(i - r - 1)]; }
                        let n = ((i + r).min(len - 1) - i.saturating_sub(r) + 1) as f32;
                        tmp[i] = sum / n;
                    }
                    for i in 0..len { let j = idx(i); self.v[j] = tmp[i]; }
                }
            }
        }
        self
    }
}

/// Straight-alpha "over": paints `color` with coverage `a` onto the pixel `dst` (r, g, b, a in 0..1).
fn over(dst: &mut [f32], color: [f32; 3], a: f32) {
    if a <= 0. { return; }
    let out_a = a + dst[3] * (1. - a);
    for k in 0..3 { dst[k] = (color[k] * a + dst[k] * dst[3] * (1. - a)) / out_a; }
    dst[3] = out_a;
}

fn circle_offsets(r: f32) -> Vec<(i64, i64)> {
    let mut v = vec![(0, 0)];
    for ring in [r * 0.5, r] {
        let n = (ring * 6.).ceil().clamp(8., 48.) as usize;
        for k in 0..n {
            let a = std::f32::consts::TAU * k as f32 / n as f32;
            v.push(((ring * a.cos()).round() as i64, (ring * a.sin()).round() as i64));
        }
    }
    v.sort_unstable();
    v.dedup();
    v
}

/// Renders the title into a `w` x `h` straight-alpha RGBA picture, centred on the canvas.
pub fn render(spec: &Spec, w: u32, h: u32) -> Vec<u8> {
    let mut canvas = vec![0u8; w as usize * h as usize * 4];
    if spec.content.trim().is_empty() || w == 0 || h == 0 { return canvas; }
    let scale = h as f32 / 1080.;
    let px = (spec.size * scale).max(3.);
    let spacing = spec.spacing * scale;
    let face = load_face(&spec.font, spec.bold, spec.italic)
        .or_else(|| load_face(BUILTIN, spec.bold, spec.italic));
    let Some(face) = face else { return canvas };

    let lines = layout(&face, spec, px, spacing, w as f32 * 0.9);
    let Some(lm) = face.font.horizontal_line_metrics(px) else { return canvas };
    let line_h = ((lm.ascent - lm.descent + lm.line_gap) * spec.line_height).max(1.);
    let block_w = lines.iter().map(|l| l.width).fold(0f32, f32::max).max(1.);
    let block_h = lines.len() as f32 * line_h;

    // padding around the block for outline, shadow and plate
    let outline_r = if spec.outline { (px * 0.055).max(1.) } else { 0. };
    let shadow_d = if spec.shadow { (px * 0.06).max(1.) } else { 0. };
    let blur_r = if spec.shadow { (px * 0.045).round().max(1.) as usize } else { 0 };
    let (plate_x, plate_y) = if spec.background { (px * 0.45, px * 0.25) } else { (0., 0.) };
    let pad = (outline_r + shadow_d + blur_r as f32 * 2. + plate_x.max(plate_y) + 4.).ceil();
    let (rw, rh) = ((block_w + pad * 2.).ceil() as usize, (block_h + pad * 2.).ceil() as usize);
    if rw > 16384 || rh > 16384 { return canvas; }

    // 1. glyph coverage
    let mut cov = Mask::new(rw, rh);
    let shear = if face.synth_italic { 0.2 } else { 0. };
    for (li, line) in lines.iter().enumerate() {
        let x0 = pad + match spec.align { 0 => 0., 2 => block_w - line.width, _ => (block_w - line.width) / 2. };
        let baseline = pad + li as f32 * line_h + lm.ascent + (line_h - (lm.ascent - lm.descent + lm.line_gap)) / 2.;
        let mut pen = x0;
        for (i, &ch) in line.text.iter().enumerate() {
            let (m, bitmap) = face.font.rasterize(ch, px);
            let gx = pen + m.xmin as f32;
            let gy = baseline - m.ymin as f32 - m.height as f32;
            for row in 0..m.height {
                let y = (gy + row as f32).round() as i64;
                let lean = shear * (baseline - (gy + row as f32));
                for col in 0..m.width {
                    let c = bitmap[row * m.width + col] as f32 / 255.;
                    if c <= 0. { continue; }
                    let fx = gx + col as f32 + lean;
                    let (ix, frac) = (fx.floor() as i64, fx - fx.floor());
                    cov.put_max(ix, y, c * (1. - frac));
                    cov.put_max(ix + 1, y, c * frac);
                    if face.synth_bold {
                        let extra = (px * 0.02).max(0.5);
                        let fx2 = fx + extra;
                        let (jx, f2) = (fx2.floor() as i64, fx2 - fx2.floor());
                        cov.put_max(jx, y, c * (1. - f2));
                        cov.put_max(jx + 1, y, c * f2);
                    }
                }
            }
            pen += advance(&face, spec, px, spacing, ch, line.text.get(i + 1).copied());
        }
        if spec.underline && !line.text.is_empty() {
            let (y0, th) = (baseline + px * 0.1, (px / 15.).max(1.));
            for yy in 0..th.ceil() as i64 {
                for xx in 0..line.width.ceil() as i64 { cov.put_max((x0 + xx as f32) as i64, (y0 + yy as f32) as i64, if (yy as f32) < th { 1. } else { th.fract() }); }
            }
        }
    }

    // 2. outline and shadow come from the glyph mask
    let outline = (outline_r > 0.).then(|| cov.dilate(&circle_offsets(outline_r)));
    let shadow = spec.shadow.then(|| {
        let base = outline.as_ref().unwrap_or(&cov);
        base.shifted(shadow_d.round() as i64, shadow_d.round() as i64).blurred(blur_r, 2)
    });

    // 3. stack: plate, shadow, outline, fill
    let lum = (0.2126 * spec.color[0] as f32 + 0.7152 * spec.color[1] as f32 + 0.0722 * spec.color[2] as f32) / 255.;
    let edge = if lum > 0.55 { [0., 0., 0.] } else { [1., 1., 1.] };
    let fill = [spec.color[0] as f32 / 255., spec.color[1] as f32 / 255., spec.color[2] as f32 / 255.];
    let mut px_buf = vec![0f32; rw * rh * 4];
    let (plate_w, plate_h) = (block_w + plate_x * 2., block_h + plate_y * 2.);
    let (pcx, pcy, rad) = (rw as f32 / 2., rh as f32 / 2., (px * 0.28).min(plate_h / 2.));
    for y in 0..rh {
        for x in 0..rw {
            let o = (y * rw + x) * 4;
            let d = &mut px_buf[o..o + 4];
            if spec.background {
                // signed distance to a rounded rectangle
                let (qx, qy) = ((x as f32 + 0.5 - pcx).abs() - (plate_w / 2. - rad), (y as f32 + 0.5 - pcy).abs() - (plate_h / 2. - rad));
                let sd = qx.max(0.).hypot(qy.max(0.)) + qx.max(qy).min(0.) - rad;
                over(d, [0., 0., 0.], (0.5 - sd).clamp(0., 1.) * 0.55);
            }
            if let Some(s) = &shadow { over(d, [0., 0., 0.], s.v[y * rw + x] * 0.7); }
            if let Some(ol) = &outline { over(d, edge, ol.v[y * rw + x]); }
            over(d, fill, cov.v[y * rw + x]);
        }
    }

    // 4. centre on the canvas
    let (ox, oy) = (((w as f32 - rw as f32) / 2.).round() as i64, ((h as f32 - rh as f32) / 2.).round() as i64);
    for y in 0..rh as i64 {
        let cy = y + oy;
        if cy < 0 || cy >= h as i64 { continue; }
        for x in 0..rw as i64 {
            let cx = x + ox;
            if cx < 0 || cx >= w as i64 { continue; }
            let s = &px_buf[(y as usize * rw + x as usize) * 4..][..4];
            let a = s[3] * spec.opacity;
            if a <= 0. { continue; }
            let o = (cy as usize * w as usize + cx as usize) * 4;
            canvas[o] = (s[0] * 255.).round().clamp(0., 255.) as u8;
            canvas[o + 1] = (s[1] * 255.).round().clamp(0., 255.) as u8;
            canvas[o + 2] = (s[2] * 255.).round().clamp(0., 255.) as u8;
            canvas[o + 3] = (a * 255.).round().clamp(0., 255.) as u8;
        }
    }
    canvas
}

/// A rendered title, cached: typing re-renders once per change and playback reuses the picture.
/// Returns the GPU cache key and the pixels.
pub fn frame(spec: &Spec, w: u32, h: u32) -> (String, Arc<Vec<u8>>) {
    static CACHE: Mutex<Vec<(u64, u32, u32, Arc<Vec<u8>>)>> = Mutex::new(Vec::new());
    let key = spec.key();
    let name = format!("title:{key:016x}:{w}x{h}");
    {
        let c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, _, px)) = c.iter().find(|e| e.0 == key && e.1 == w && e.2 == h) { return (name, px.clone()); }
    }
    let px = Arc::new(render(spec, w, h));
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    c.push((key, w, h, px.clone()));
    if c.len() > 8 { c.remove(0); }
    (name, px)
}

// ---- tests --------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec::from_json(&serde_json::json!({ "content": "Hello" }), &serde_json::json!({ "size": 90.0, "shadow": false, "bold": false }))
    }
    const W: u32 = 960;
    const H: u32 = 540;

    /// Bounding box (x0, y0, x1, y1) and total alpha of the picture.
    fn stats(px: &[u8]) -> (usize, usize, usize, usize, f64) {
        let (mut x0, mut y0, mut x1, mut y1, mut sum) = (usize::MAX, usize::MAX, 0, 0, 0f64);
        for y in 0..H as usize { for x in 0..W as usize {
            let a = px[(y * W as usize + x) * 4 + 3];
            if a > 8 { x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x); y1 = y1.max(y); }
            sum += a as f64;
        } }
        (x0, y0, x1, y1, sum)
    }

    #[test]
    fn text_is_drawn_in_the_requested_colour_and_centred() {
        let mut s = spec();
        s.color = [255, 0, 0];
        let px = render(&s, W, H);
        let (x0, y0, x1, y1, sum) = stats(&px);
        assert!(sum > 0., "nothing was drawn");
        let (cx, cy) = ((x0 + x1) as f32 / 2., (y0 + y1) as f32 / 2.);
        assert!((cx - W as f32 / 2.).abs() < 12. && (cy - H as f32 / 2.).abs() < 30., "centre at {cx},{cy}");
        let solid = px.chunks_exact(4).filter(|p| p[3] == 255).collect::<Vec<_>>();
        assert!(!solid.is_empty() && solid.iter().all(|p| p[0] == 255 && p[1] == 0 && p[2] == 0), "solid pixels are not red");
    }

    #[test]
    fn size_spacing_and_line_height_work() {
        let base = stats(&render(&spec(), W, H));
        let mut big = spec(); big.size = 180.;
        let b = stats(&render(&big, W, H));
        assert!((b.2 - b.0) as f32 > (base.2 - base.0) as f32 * 1.6, "size doubled but width grew {} -> {}", base.2 - base.0, b.2 - b.0);
        let mut wide = spec(); wide.spacing = 30.;
        let w = stats(&render(&wide, W, H));
        // 4 gaps in "Hello" x 30 px (at 1080p) x 0.5 for this 540p canvas = 60 px
        let grown = (w.2 - w.0) as f32 - (base.2 - base.0) as f32;
        assert!((grown - 60.).abs() < 8., "spacing 30 widened the text by {grown} px, expected about 60");
        let mut two = spec(); two.content = "Hello\nHello".into();
        let t1 = stats(&render(&two, W, H));
        two.line_height = 2.;
        let t2 = stats(&render(&two, W, H));
        assert!(t2.3 - t2.1 > t1.3 - t1.1 + 40, "line height 200 % did not spread the lines: {} vs {}", t1.3 - t1.1, t2.3 - t2.1);
    }

    #[test]
    fn style_flags_change_the_picture() {
        let base = stats(&render(&spec(), W, H));
        let flag = |f: &dyn Fn(&mut Spec)| { let mut s = spec(); f(&mut s); stats(&render(&s, W, H)) };
        assert!(flag(&|s| s.bold = true).4 > base.4 * 1.05, "bold adds no weight");
        assert!(flag(&|s| s.italic = true).2 > base.2, "italic does not lean the text");
        assert!(flag(&|s| s.underline = true).3 > base.3, "underline adds nothing below the text");
        assert!(flag(&|s| s.outline = true).4 > base.4 * 1.2, "outline adds no ink");
        let sh = flag(&|s| s.shadow = true);
        assert!(sh.4 > base.4 * 1.1 && sh.3 >= base.3, "shadow adds nothing");
        let bg = flag(&|s| s.background = true);
        assert!(bg.0 + 12 < base.0 && bg.4 > base.4 * 3., "background plate is missing");
    }

    #[test]
    fn alignment_wrap_and_opacity() {
        let mut s = spec();
        s.content = "A\nA much longer second line".into();
        let centre = render(&s, W, H);
        s.align = 0;
        let left = render(&s, W, H);
        // the short first line starts further left when left aligned
        let first_line_left = |px: &[u8]| (0..(H as usize / 2 - 20)).flat_map(|y| (0..W as usize).map(move |x| (x, y))).find(|&(x, y)| px[(y * W as usize + x) * 4 + 3] > 8).map(|p| p.0).unwrap();
        assert!(first_line_left(&left) < first_line_left(&centre) - 40, "alignment did not move the short line");
        // long text wraps instead of running off the canvas
        let mut long = spec(); long.content = "word ".repeat(40);
        let (x0, _, x1, _, _) = stats(&render(&long, W, H));
        assert!(x0 >= (W as f32 * 0.04) as usize && x1 <= (W as f32 * 0.96) as usize, "wrapped text still leaves the canvas: {x0}..{x1}");
        // opacity scales alpha
        let mut half = spec(); half.opacity = 0.5;
        let (full, h) = (stats(&render(&spec(), W, H)).4, stats(&render(&half, W, H)).4);
        assert!((h / full - 0.5).abs() < 0.02, "opacity 50 % gave {}", h / full);
        assert!(render(&Spec { content: "   ".into(), ..spec() }, W, H).iter().all(|b| *b == 0), "blank text must draw nothing");
    }

    #[test]
    fn resolution_independent() {
        let a = stats(&render(&spec(), W, H));
        let big = render(&spec(), W * 2, H * 2);
        let (mut x0, mut x1) = (usize::MAX, 0);
        for y in 0..(H * 2) as usize { for x in 0..(W * 2) as usize { if big[(y * (W * 2) as usize + x) * 4 + 3] > 8 { x0 = x0.min(x); x1 = x1.max(x); } } }
        let ratio = (x1 - x0) as f32 / (a.2 - a.0) as f32;
        assert!((ratio - 2.).abs() < 0.1, "text at 2x canvas is {ratio}x wide");
    }

    /// The heaviest title (outline, shadow and background plate, three lines) at full HD must not
    /// stall a frame, and a repeated frame must come from the cache.
    #[test]
    fn a_full_hd_title_renders_quickly_and_repeats_from_the_cache() {
        let mut s = Spec::from_json(&serde_json::json!({ "content": "A title that is long enough to wrap onto a second and third line on screen" }),
            &serde_json::json!({ "size": 120.0, "outline": true, "shadow": true, "background": true }));
        s.color = [250, 240, 200];
        let t = std::time::Instant::now();
        let first = frame(&s, 1920, 1080);
        let cold = t.elapsed();
        let t = std::time::Instant::now();
        let again = frame(&s, 1920, 1080);
        let warm = t.elapsed();
        println!("1080p title: {cold:?} cold, {warm:?} cached");
        assert!(std::sync::Arc::ptr_eq(&first.1, &again.1), "the same title was rendered twice");
        assert!(cold < std::time::Duration::from_millis(1500), "a full HD title took {cold:?}");
        assert!(warm < std::time::Duration::from_millis(5), "a cached title took {warm:?}");
    }
}
