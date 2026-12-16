// Effects tab (inspector page 2). The catalogue is Stella's 16 effects (`inspect::FX`); clicking a
// tile applies or removes one. Each applied effect gets a card with a bypass eye, a remove
// button and every parameter as a slider plus a typeable value. The tile pictures are the real
// shader rendering each effect over a sample scene (see `render_thumbs`).
use super::*;
use crate::gpu::{GpuLayerFrame, GpuPreviewRenderer, LayerUniforms};
use crate::inspect::{self as ins};
use crate::panels::*;

const THUMB_W: u32 = 264;
const THUMB_H: u32 = 148;
/// Tile pictures are a few hundred pixels wide, so the shader would show pixel-sized parameters
/// at a fraction of their strength; they are drawn this much stronger so the character reads.
const THUMB_PX_BOOST: f32 = 3.5;

impl Editor {
    pub(crate) fn tab_effects(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        let applied: Vec<usize> = (0..ins::FX.len()).filter(|&i| ins::FX[i].applied(&|k, d| self.v_dyn(k, d))).collect();
        if !applied.is_empty() {
            if self.section(ui, c, 10, &format!("Applied ({})", applied.len()), 7) {
                for i in applied { self.fx_card(ui, c, i); }
            }
            c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
            c.y += 8.;
        }
        if self.section(ui, c, 11, "Effects", 0) {
            self.chips(ui, c, "fx.cat", &ins::FX_CATS, 62.);
            self.fx_grid(ui, c);
        }
        c.y += 10.;
    }

    /// Applies an effect, or removes it when it is already on.
    fn fx_toggle(&mut self, i: usize) {
        let fx = &ins::FX[i];
        if fx.applied(&|k, d| self.v_dyn(k, d)) {
            self.fx_remove(i);
        } else {
            self.vals.insert(fx.on, 1.);
            self.vals.remove(fx.off);
            self.scroll[2] = 0.; // the new card is at the top
        }
        self.shown = None;
    }

    /// Removes an effect and forgets its settings, so applying it again starts from the defaults.
    fn fx_remove(&mut self, i: usize) {
        let fx = &ins::FX[i];
        for k in [fx.on, fx.off] { self.vals.remove(k); }
        if let Some((m, _)) = fx.mode { self.vals.remove(m); }
        for p in fx.params { self.vals.remove(p.key); }
        self.shown = None;
    }

    fn fx_card(&mut self, ui: &mut egui::Ui, c: &mut Cur, i: usize) {
        let fx = &ins::FX[i];
        let (bypassed, mode) = { let g = |k: &str, d: f32| self.v_dyn(k, d); (fx.bypassed(&g), fx.mode_index(&g)) };
        let collapsed = self.fx_collapsed.contains(fx.id);
        let rows: Vec<&'static ins::P> = fx.params.iter().filter(|p| p.modes == 0 || p.modes & (1 << mode) != 0).collect();
        let head_h = 38.;
        let note = rows.is_empty() && fx.mode.is_none();
        let body_h = if collapsed { 0. } else { 6. + if fx.mode.is_some() { 34. } else { 0. } + rows.len() as f32 * 36. + if note { 26. } else { 0. } };
        let card_r = Rect::from_min_size(c.at(10., 0.), vec2(c.w - 20., head_h + body_h));
        if c.seen(card_r) {
            c.p.rect_filled(card_r, 10., white(10));
            c.p.rect_stroke(card_r, 10., Stroke::new(1.0_f32, white(24)), StrokeKind::Inside);
            let hr = Rect::from_min_size(card_r.min, vec2(card_r.width(), head_h));
            let name_hit = Rect::from_min_max(hr.min, pos2(hr.right() - 70., hr.bottom()));
            if let Some(res) = hit_in(ui, &*c, Id::new(("fxcol", fx.id)), name_hit, Sense::click()) {
                if res.clicked() { if collapsed { self.fx_collapsed.remove(fx.id); } else { self.fx_collapsed.insert(fx.id); } }
            }
            chev(&c.p, pos2(hr.left() + 16., hr.center().y), !collapsed, INK);
            c.p.text(pos2(hr.left() + 30., hr.center().y), Align2::LEFT_CENTER, fx.name, semibold(13.), if bypassed { dim() } else { INK });

            // bypass eye
            let er = Rect::from_center_size(pos2(hr.right() - 50., hr.center().y), vec2(28., 28.));
            let mut ecol = if bypassed { white(80) } else { INK };
            if let Some(res) = hit_in(ui, &*c, Id::new(("fxeye", fx.id)), er, Sense::click()) {
                if res.hovered() { ecol = Color32::WHITE; }
                if res.clicked() {
                    if bypassed { self.vals.remove(fx.off); } else { self.vals.insert(fx.off, 1.); }
                    self.shown = None;
                }
                res.on_hover_text(if bypassed { "Turn the effect back on" } else { "Bypass (keeps the settings)" });
            }
            eye(&c.p, er.center(), ecol);
            if bypassed { c.p.line_segment([er.center() + vec2(-7., 6.), er.center() + vec2(7., -6.)], Stroke::new(1.5_f32, ecol)); }

            // remove
            let xr = Rect::from_center_size(pos2(hr.right() - 20., hr.center().y), vec2(28., 28.));
            let mut xcol = dim();
            if let Some(res) = hit_in(ui, &*c, Id::new(("fxdel", fx.id)), xr, Sense::click()) {
                if res.hovered() { xcol = Color32::WHITE; }
                if res.clicked() { self.fx_remove(i); }
                res.on_hover_text("Remove the effect");
            }
            let (xc, st) = (xr.center(), Stroke::new(1.6_f32, xcol));
            c.p.line_segment([xc + vec2(-4., -4.), xc + vec2(4., 4.)], st);
            c.p.line_segment([xc + vec2(-4., 4.), xc + vec2(4., -4.)], st);
        }
        c.y += head_h;
        if collapsed { c.y += 8.; return; }
        if let Some((key, names)) = fx.mode { self.chips(ui, c, key, names, 78.); }
        for p in rows { self.srow(ui, c, p, None, None); }
        if note {
            c.p.text(c.at(20., 13.), Align2::LEFT_CENTER, "Flips the picture left to right.", sans(12.), dim());
            c.y += 26.;
        }
        c.y += 6. + 8.;
    }

    fn fx_grid(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        let cat = (self.v("fx.cat", 0.) as usize).min(ins::FX_CATS.len() - 1);
        let list: Vec<usize> = (0..ins::FX.len()).filter(|&i| cat == 0 || ins::FX[i].cat as usize == cat).collect();
        let gap = 8.;
        let tw = (c.w - 32. - gap) / 2.;
        let th = tw * THUMB_H as f32 / THUMB_W as f32;
        let rh = th + 28.;
        let mut clicked = None;
        for (n, &i) in list.iter().enumerate() {
            let fx = &ins::FX[i];
            let (col, row) = ((n % 2) as f32, (n / 2) as f32);
            let r = Rect::from_min_size(pos2(c.x0 + 16. + col * (tw + gap), c.y + 4. + row * (rh + 6.)), vec2(tw, rh));
            if !c.seen(r) { continue; }
            let on = fx.applied(&|k, d| self.v_dyn(k, d));
            let pic = Rect::from_min_size(r.min, vec2(tw, th));
            c.p.rect_filled(pic, 7., rgba(0, 0, 0, 110));
            if let Some(tex) = self.fx_thumbs.get(fx.id) {
                c.p.image(tex.id(), pic.shrink(1.), Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)), Color32::WHITE);
            }
            let mut hover = false;
            if let Some(res) = hit_in(ui, &*c, Id::new(("fxtile", fx.id)), r, Sense::click()) {
                hover = res.hovered();
                if res.clicked() { clicked = Some(i); }
            }
            c.p.rect_stroke(pic, 7., Stroke::new(if on { 2.0_f32 } else { 1.0_f32 }, if on { ACCENT } else { white(if hover { 100 } else { 34 }) }), StrokeKind::Inside);
            c.p.text(pos2(r.left() + 4., r.bottom() - 11.), Align2::LEFT_CENTER, fx.name, sans(12.), if on { INK } else { dim() });
            if on {
                let b = pic.right_top() + vec2(-12., 12.);
                c.p.circle_filled(b, 8., ACCENT);
                let st = Stroke::new(1.6_f32, Color32::WHITE);
                c.p.line_segment([b + vec2(-3.5, 0.), b + vec2(-1., 2.8)], st);
                c.p.line_segment([b + vec2(-1., 2.8), b + vec2(3.8, -2.6)], st);
            }
        }
        if let Some(i) = clicked { self.fx_toggle(i); }
        c.y += 4. + ((list.len() + 1) / 2) as f32 * (rh + 6.) + 6.;
    }
}

// ---- tile pictures ------------------------------------------------------------------------------

fn mix(a: f32, b: f32, t: f32) -> f32 { a + (b - a) * t }

/// A sample picture with a sky, a sun, hills, a bright tower and a few thin lines, so that
/// blur, sharpen, glow, grain, colour fringing and so on all have something to work on.
pub fn sample_scene(w: u32, h: u32) -> Vec<u8> {
    let (wf, hf) = (w as f32, h as f32);
    let aspect = wf / hf;
    let mut px = vec![255u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32 / wf, y as f32 / hf);
            let t = (v / 0.72).min(1.).powf(1.5);
            let mut c = [mix(34., 252., t), mix(62., 170., t), mix(150., 118., t)];
            // sun with a soft halo
            let d = (((u - 0.7) * aspect).powi(2) + (v - 0.36).powi(2)).sqrt();
            let halo = (1. - d / 0.42).clamp(0., 1.).powi(2) * 0.55;
            let disc = (1. - (d - 0.085) / 0.012).clamp(0., 1.);
            for (k, s) in [255., 190., 120.].iter().enumerate() { c[k] += halo * s * 0.55; }
            for (k, s) in [255., 246., 214.].iter().enumerate() { c[k] = mix(c[k], *s, disc); }
            // two hill layers
            let h1 = 0.66 + 0.05 * (u * 7.0).sin() + 0.025 * (u * 19.0 + 1.).sin();
            let h2 = 0.80 + 0.04 * (u * 5.0 + 2.).sin();
            if v > h2 { c = [22., 52., 44.]; } else if v > h1 { c = [38., 70., 96.]; }
            // a bright tower, and two thin diagonal lines for edges
            if (u - 0.22).abs() < 0.012 && v > 0.30 && v < h2 { c = [244., 244., 238.]; }
            let diag = ((u * aspect * 2.2 - v * 2.0) - 0.9).abs();
            if diag < 0.006 && v < h1 { c = [250., 250., 250.]; }
            let diag2 = ((u * aspect * 2.2 + v * 2.0) - 3.0).abs();
            if diag2 < 0.005 && v < h1 { c = [30., 30., 36.]; }
            let o = ((y * w + x) * 4) as usize;
            for k in 0..3 { px[o + k] = c[k].clamp(0., 255.) as u8; }
        }
    }
    px
}

/// Amounts used for the tile pictures only.
const TILE_STRENGTH: &[(&str, f32)] = &[
    ("fx.blur.amount", 70.), ("fx.sharpen.amount", 100.), ("fx.chromatic.amount", 100.), ("fx.chromatic.offset", 6.),
    ("fx.halation.amount", 80.), ("fx.grain.amount", 60.),
];

/// Renders every effect on the sample scene with the real shader. One entry per effect id.
pub fn render_thumbs() -> Vec<(&'static str, u32, u32, Vec<u8>)> {
    let scene = sample_scene(THUMB_W, THUMB_H);
    let mut out = Vec::new();
    for fx in &ins::FX {
        let mut over: std::collections::HashMap<&str, f32> = std::collections::HashMap::new();
        over.insert(fx.on, 1.);
        for p in fx.params.iter().filter(|p| p.unit == " px") {
            over.insert(p.key, p.norm((p.def * THUMB_PX_BOOST).min(p.hi)));
        }
        // the gentle defaults of a few effects barely show on a small picture, so their tiles use a
        // stronger amount (the effect itself still starts at its default when applied)
        for (key, real) in TILE_STRENGTH {
            if let Some(p) = fx.params.iter().find(|p| p.key == *key) { over.insert(p.key, p.norm(*real)); }
        }
        let get = |k: &str, d: f32| *over.get(k).unwrap_or(&d);
        let uniforms = LayerUniforms::from_props(&ins::props_from_vals(&get), 0.37);
        let layer = GpuLayerFrame { key: "fx-sample", source_key: "fx-sample", pixels: &scene, width: THUMB_W, height: THUMB_H, uniforms };
        if let Ok(pixels) = GpuPreviewRenderer::composite_rgba(&[layer], THUMB_W, THUMB_H) {
            out.push((fx.id, THUMB_W, THUMB_H, pixels));
        }
    }
    out
}
