// Right-hand inspector: one page per bottom-toolbar tab.
// 0 Transform, 1 Color (Basic / Wheels / HSL / Curves), 2 Effects, 3 Sound, 4 Text.
// Appearance only: values are kept in `Editor::vals` so sliders/toggles feel alive, nothing is applied.
use super::*;

const BLUE: Color32 = Color32::from_rgb(120, 160, 255);

// (title, x key, y key, luma key)
const WHEELS: [(&str, &str, &str, &str); 4] = [
    ("Shadows", "w.lx", "w.ly", "w.ll"),
    ("Midtones", "w.mx", "w.my", "w.ml"),
    ("Highlights", "w.hx", "w.hy", "w.hl"),
    ("Master", "w.ox", "w.oy", "w.ol"),
];
const EQ: [(&str, &str); 5] = [("s.eq0", "60"), ("s.eq1", "250"), ("s.eq2", "1k"), ("s.eq3", "4k"), ("s.eq4", "12k")];
const EFFECTS: [&str; 8] = ["Gaussian Blur", "Glow", "Vignette", "Film Grain", "Sharpen", "Chromatic", "Pixelate", "Glitch"];
// (hue, swatch colour) for each HSL band
const HSL_BANDS: [(f32, (u8, u8, u8)); 8] = [
    (0.0, (239, 68, 68)), (0.07, (249, 115, 22)), (0.13, (234, 179, 8)), (0.39, (34, 197, 94)),
    (0.52, (6, 182, 212)), (0.60, (59, 130, 246)), (0.72, (139, 92, 246)), (0.91, (236, 72, 153)),
];
// separate hue / saturation / lightness values for "all" and every band
const HSL_KEYS: [[&str; 3]; 9] = [
    ["hsl0.h", "hsl0.s", "hsl0.l"],
    ["hsl1.h", "hsl1.s", "hsl1.l"],
    ["hsl2.h", "hsl2.s", "hsl2.l"],
    ["hsl3.h", "hsl3.s", "hsl3.l"],
    ["hsl4.h", "hsl4.s", "hsl4.l"],
    ["hsl5.h", "hsl5.s", "hsl5.l"],
    ["hsl6.h", "hsl6.s", "hsl6.l"],
    ["hsl7.h", "hsl7.s", "hsl7.l"],
    ["hsl8.h", "hsl8.s", "hsl8.l"],
];
const SWATCH: [(u8, u8, u8); 8] = [
    (255, 255, 255), (20, 20, 24), (237, 39, 50), (250, 150, 40), (250, 220, 60), (60, 190, 110), (74, 125, 230), (160, 90, 220),
];

/// Where the next row goes. `y` already includes the scroll offset.
struct Cur { p: egui::Painter, area: Rect, y: f32, x0: f32, w: f32 }
impl Cur {
    fn seen(&self, r: Rect) -> bool { r.intersects(self.area) }
    fn row(&self, h: f32) -> Rect { Rect::from_min_size(pos2(self.x0, self.y), vec2(self.w, h)) }
    fn at(&self, x: f32, dy: f32) -> Pos2 { pos2(self.x0 + x, self.y + dy) }
}

// ---- small drawing helpers ---------------------------------------------------

fn hsv(h: f32, s: f32, v: f32) -> Color32 {
    let h = h.rem_euclid(1.) * 6.;
    let i = h.floor();
    let f = h - i;
    let (p, q, t) = (v * (1. - s), v * (1. - s * f), v * (1. - s * (1. - f)));
    let (r, g, b) = match i as i32 { 0 => (v, t, p), 1 => (q, v, p), 2 => (p, v, t), 3 => (p, q, v), 4 => (t, p, v), _ => (v, p, q) };
    Color32::from_rgb((r * 255.) as u8, (g * 255.) as u8, (b * 255.) as u8)
}

/// Horizontal multi-stop gradient.
fn grad_multi(p: &egui::Painter, r: Rect, cols: &[Color32]) {
    let n = cols.len();
    let mut m = egui::Mesh::default();
    for (i, c) in cols.iter().enumerate() {
        let x = r.left() + r.width() * i as f32 / (n - 1) as f32;
        m.colored_vertex(pos2(x, r.top()), *c);
        m.colored_vertex(pos2(x, r.bottom()), *c);
    }
    for i in 0..(n as u32 - 1) {
        let b = i * 2;
        m.add_triangle(b, b + 1, b + 2);
        m.add_triangle(b + 1, b + 2, b + 3);
    }
    p.add(m);
}

fn chev(p: &egui::Painter, c: Pos2, open: bool, col: Color32) {
    let st = Stroke::new(1.5, col);
    if open {
        p.line_segment([pos2(c.x - 4., c.y - 2.), pos2(c.x, c.y + 2.)], st);
        p.line_segment([pos2(c.x, c.y + 2.), pos2(c.x + 4., c.y - 2.)], st);
    } else {
        p.line_segment([pos2(c.x - 2., c.y - 4.), pos2(c.x + 2., c.y)], st);
        p.line_segment([pos2(c.x + 2., c.y), pos2(c.x - 2., c.y + 4.)], st);
    }
}

/// Dark rounded value box with a thin light border.
fn field(p: &egui::Painter, r: Rect, s: &str) {
    p.rect_filled(r, 6., rgba(0, 0, 0, 52));
    p.rect_stroke(r, 6., Stroke::new(1., white(40)), StrokeKind::Inside);
    p.text(r.center(), Align2::CENTER_CENTER, s, sans(12.), INK);
}

/// Same box with a caption on the left and the value on the right.
fn field2(p: &egui::Painter, r: Rect, cap: &str, val: &str) {
    p.rect_filled(r, 6., rgba(0, 0, 0, 52));
    p.rect_stroke(r, 6., Stroke::new(1., white(40)), StrokeKind::Inside);
    p.text(r.left_center() + vec2(9., 0.), Align2::LEFT_CENTER, cap, sans(11.), dim());
    p.text(r.right_center() - vec2(9., 0.), Align2::RIGHT_CENTER, val, sans(12.), INK);
}

fn dropdown(p: &egui::Painter, r: Rect, s: &str) {
    p.rect_filled(r, 6., rgba(0, 0, 0, 52));
    p.rect_stroke(r, 6., Stroke::new(1., white(40)), StrokeKind::Inside);
    p.text(r.left_center() + vec2(10., 0.), Align2::LEFT_CENTER, s, sans(12.), INK);
    chev(p, r.right_center() - vec2(14., 0.), true, dim());
}

fn auto_btn(p: &egui::Painter, c: Pos2) {
    let r = Rect::from_center_size(c, vec2(50., 22.));
    p.rect_filled(r, 6., rgba(74, 125, 230, 150));
    p.rect_stroke(r, 6., Stroke::new(1., white(55)), StrokeKind::Inside);
    star(p, r.left_center() + vec2(14., 0.), 5., Color32::WHITE);
    p.text(r.center() + vec2(7., 0.), Align2::CENTER_CENTER, "Auto", sans(11.), Color32::WHITE);
}

fn hit_in(ui: &mut egui::Ui, c: &Cur, id: Id, r: Rect, sense: Sense) -> Option<Response> {
    let v = r.intersect(c.area);
    if v.width() <= 0. || v.height() <= 0. { return None; }
    let res = ui.interact(v, id, sense);
    if res.hovered() { ui.ctx().set_cursor_icon(CursorIcon::PointingHand); }
    Some(res)
}

/// Weighted follow: glides toward `target`, quick to start and soft to settle.
fn ease(ctx: &egui::Context, id: Id, target: f32) -> f32 {
    let dt = ctx.input(|i| i.stable_dt.min(0.05));
    let prev = ctx.data(|d| d.get_temp::<f32>(id)).unwrap_or(target);
    let mut now = prev + (target - prev) * (1. - (-20. * dt).exp()); // higher = snappier
    if (target - now).abs() < 0.001 { now = target; } else { ctx.request_repaint(); }
    ctx.data_mut(|d| d.insert_temp(id, now));
    now
}

/// Slider whose fill starts at `origin` (0 = left, 0.5 = centre for +/- values); optional gradient track.
fn slider2(ui: &mut egui::Ui, p: &egui::Painter, id: &'static str, rect: Rect, v: &mut f32, origin: f32, track: Option<&[Color32]>, area: Rect) {
    let hr = rect.expand2(vec2(2., 9.)).intersect(area);
    if hr.width() > 0. && hr.height() > 0. {
        let r = ui.interact(hr, Id::new(("sl2", id)), Sense::click_and_drag());
        if r.hovered() { ui.ctx().set_cursor_icon(CursorIcon::PointingHand); }
        if r.dragged() || r.clicked() {
            if let Some(pt) = r.interact_pointer_pos() { *v = ((pt.x - rect.left()) / rect.width()).clamp(0., 1.); }
        }
    }
    let y = rect.center().y;
    let shown = ease(ui.ctx(), Id::new(("ease.sl", id)), *v);
    match track {
        Some(cols) => {
            // rounded ends in the first and last colours
            p.circle_filled(pos2(rect.left(), y), 3., cols[0]);
            p.circle_filled(pos2(rect.right(), y), 3., cols[cols.len() - 1]);
            grad_multi(p, Rect::from_min_max(pos2(rect.left(), y - 3.), pos2(rect.right(), y + 3.)), cols);
        }
        None => {
            p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(3., white(40)));
            let x0 = rect.left() + rect.width() * origin;
            let x1 = rect.left() + rect.width() * shown;
            p.line_segment([pos2(x0.min(x1), y), pos2(x0.max(x1), y)], Stroke::new(3., ACCENT));
            if origin > 0. { p.line_segment([pos2(x0, y - 4.), pos2(x0, y + 4.)], Stroke::new(1., white(70))); }
        }
    }
    p.circle(pos2(rect.left() + rect.width() * shown, y), 8., Color32::WHITE, Stroke::new(1., white(80)));
}

/// Hue (0..1) at a screen-space direction.
fn wheel_hue(d: egui::Vec2) -> f32 { (d.y.atan2(d.x) / std::f32::consts::TAU + 100. / 360.).rem_euclid(1.) }

fn grade_wheel(p: &egui::Painter, ctr: Pos2, r: f32, h: egui::Vec2) {
    const N: u32 = 72;
    // (radius, saturation, value): dark centre, richer toward the rim
    let rings = [(0.35, 0.25, 0.22), (0.7, 0.55, 0.36), (1.0, 0.75, 0.58)];
    let mut m = egui::Mesh::default();
    m.colored_vertex(ctr, Color32::from_rgb(38, 39, 44));
    for (f, sat, val) in rings {
        for i in 0..N {
            let d = egui::Vec2::angled(i as f32 / N as f32 * std::f32::consts::TAU);
            m.colored_vertex(ctr + d * r * f, hsv(wheel_hue(d), sat, val));
        }
    }
    for i in 0..N {
        let j = (i + 1) % N;
        m.add_triangle(0, 1 + i, 1 + j);
        for k in 0..2 {
            let (a, b) = (1 + k * N, 1 + (k + 1) * N);
            m.add_triangle(a + i, b + i, b + j);
            m.add_triangle(a + i, b + j, a + j);
        }
    }
    p.add(m);
    p.circle_stroke(ctr, r, Stroke::new(1.2, white(55)));

    // puck: filled with the picked colour, white ring, soft shadow
    let at = ctr + h * r * 0.82;
    let fill = if h.length() < 0.02 { Color32::from_rgb(150, 152, 160) } else { hsv(wheel_hue(h), 0.25 + 0.5 * h.length().min(1.), 1.) };
    p.circle_filled(at + vec2(0., 2.), 11., rgba(0, 0, 0, 70));
    p.circle(at, 8.5, fill, Stroke::new(2.5, Color32::WHITE));
}

fn align_icon(p: &egui::Painter, c: Pos2, kind: usize, col: Color32) {
    let st = Stroke::new(1.5, col);
    for (k, &len) in [10f32, 6., 10., 6.].iter().enumerate() {
        let y = c.y - 5.5 + k as f32 * 3.6;
        let (x0, x1) = match kind { 0 => (c.x - 6., c.x - 6. + len), 1 => (c.x - len / 2., c.x + len / 2.), _ => (c.x + 6. - len, c.x + 6.) };
        p.line_segment([pos2(x0, y), pos2(x1, y)], st);
    }
}

fn capsule(c: Pos2, len: f32, wid: f32, ang: f32) -> Vec<Pos2> {
    let (hl, r) = (len / 2. - wid / 2., wid / 2.);
    let (ca, sa) = (ang.cos(), ang.sin());
    let rot = |x: f32, y: f32| pos2(c.x + x * ca - y * sa, c.y + x * sa + y * ca);
    let mut pts = Vec::new();
    for k in 0..=8 { let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * k as f32 / 8.; pts.push(rot(hl + r * a.cos(), r * a.sin())); }
    for k in 0..=8 { let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * k as f32 / 8.; pts.push(rot(-hl + r * a.cos(), r * a.sin())); }
    pts
}

/// Chain-link icon: links overlap when linked, pull apart when not.
fn link_icon(p: &egui::Painter, c: Pos2, col: Color32, linked: bool) {
    let ang = -0.62f32;
    let off = if linked { 4.5 } else { 8. };
    let d = vec2(ang.cos(), ang.sin()) * off;
    let st = Stroke::new(1.7, col);
    p.add(Shape::closed_line(capsule(c - d, 13., 8., ang), st));
    p.add(Shape::closed_line(capsule(c + d, 13., 8., ang), st));
}

fn eye(p: &egui::Painter, c: Pos2, col: Color32) {
    let mut pts = Vec::new();
    for k in 0..=12 { let u = k as f32 / 12.; pts.push(pos2(c.x - 7. + 14. * u, c.y - 3.6 * (std::f32::consts::PI * u).sin())); }
    for k in (0..=12).rev() { let u = k as f32 / 12.; pts.push(pos2(c.x - 7. + 14. * u, c.y + 3.6 * (std::f32::consts::PI * u).sin())); }
    p.add(Shape::closed_line(pts, Stroke::new(1.3, col)));
    p.circle_filled(c, 1.8, col);
}

// ---- inspector ---------------------------------------------------------------

impl Editor {
    fn v(&self, k: &'static str, d: f32) -> f32 { *self.vals.get(k).unwrap_or(&d) }

    pub fn inspector(&mut self, ui: &mut egui::Ui, paint: &egui::Painter, ins: Rect) {
        card(paint, ins);
        let ctx = ui.ctx().clone();
        let tab = self.tab;
        let hovered = ctx.input(|i| i.pointer.hover_pos()).map_or(false, |p| ins.contains(p));
        if hovered { self.scroll[tab] += ctx.input(|i| i.smooth_scroll_delta.y); }
        let max = (self.content_h - ins.height() + 12.).max(0.);
        self.scroll[tab] = self.scroll[tab].clamp(-max, 0.);

        let inner = ins.shrink(1.);
        let mut c = Cur { p: paint.with_clip_rect(inner), area: inner, y: ins.top() + 8. + self.scroll[tab], x0: ins.left(), w: ins.width() };
        match tab {
            0 => self.tab_transform(ui, &mut c),
            1 => self.tab_color(ui, &mut c),
            2 => self.tab_effects(ui, &mut c),
            3 => self.tab_sound(ui, &mut c),
            _ => self.tab_text(ui, &mut c),
        }
        self.content_h = c.y - (ins.top() + self.scroll[tab]);

        if max > 0. {
            let vis = ins.height() - 12.;
            let th = (vis * vis / self.content_h).clamp(24., vis);
            let ty = ins.top() + 6. + (vis - th) * (-self.scroll[tab] / max);
            paint.rect_filled(Rect::from_min_size(pos2(ins.right() - 6., ty), vec2(3., th)), 1.5, white(46));
        }
    }

    // ---- reusable rows ----

    /// Collapsible section header. ctl: 0 none, 2 auto button, 3 reset wheels, 4 reset HSL.
    fn section(&mut self, ui: &mut egui::Ui, c: &mut Cur, idx: usize, name: &str, ctl: u8) -> bool {
        let r = c.row(30.);
        if c.seen(r) {
            let hit_r = Rect::from_min_max(r.min, pos2(r.right() - 80., r.bottom()));
            if let Some(res) = hit_in(ui, &*c, Id::new(("sec", idx)), hit_r, Sense::click()) {
                if res.clicked() { self.open[idx] = !self.open[idx]; }
            }
            chev(&c.p, c.at(22., 15.), self.open[idx], INK);
            c.p.text(c.at(40., 15.), Align2::LEFT_CENTER, name, sans(13.), INK);
            match ctl {
                2 => auto_btn(&c.p, c.at(c.w - 40., 15.)),
                3 | 4 => {
                    let br = Rect::from_center_size(c.at(c.w - 40., 15.), vec2(56., 22.));
                    let mut col = dim();
                    if let Some(res) = hit_in(ui, &*c, Id::new(("reset", ctl)), br, Sense::click()) {
                        if res.hovered() { col = INK; }
                        if res.clicked() && ctl == 4 {
                            for k in HSL_KEYS.iter().flatten() { self.vals.insert(*k, 0.5); }
                        } else if res.clicked() {
                            for (_, kx, ky, kl) in WHEELS {
                                self.vals.insert(kx, 0.);
                                self.vals.insert(ky, 0.);
                                self.vals.insert(kl, 0.5);
                            }
                        }
                    }
                    c.p.text(br.center(), Align2::CENTER_CENTER, "Reset", sans(12.), col);
                }
                _ => {}
            }
        }
        c.y += 30.;
        self.open[idx]
    }

    /// Centre link button: when on, it ties opposite values together.
    fn link_btn(&mut self, ui: &mut egui::Ui, c: &Cur, key: &'static str, ctr: Pos2) {
        let on = self.v(key, 0.) > 0.5;
        let r = Rect::from_center_size(ctr, vec2(34., 34.));
        if let Some(res) = hit_in(ui, c, Id::new(("link", key)), r, Sense::click()) {
            if res.clicked() { self.vals.insert(key, if on { 0. } else { 1. }); }
        }
        c.p.rect_filled(r, 9., if on { rgba(74, 125, 230, 190) } else { white(14) });
        c.p.rect_stroke(r, 9., Stroke::new(1., white(if on { 70 } else { 36 })), StrokeKind::Inside);
        link_icon(&c.p, ctr, if on { Color32::WHITE } else { dim() }, on);
    }

    /// Per-property keyframe control: previous, add/remove at playhead, next.
    fn kf(&mut self, ui: &mut egui::Ui, c: &Cur, key: &'static str, pos: Pos2) {
        const EPS: f32 = 1. / 60.;
        let head = self.head;
        let value = self.value_for(key);
        let times = self.keys.entry(key).or_default();
        let here = times.iter().position(|k| (k.0 - head).abs() < EPS);
        let prev = times.iter().map(|k| k.0).filter(|t| *t < head - EPS).reduce(f32::max);
        let next = times.iter().map(|k| k.0).filter(|t| *t > head + EPS).reduce(f32::min);

        for (dir, target) in [(-1f32, prev), (1., next)] {
            let a = pos + vec2(16. * dir, 0.);
            let mut col = if target.is_some() { INK } else { white(60) };
            if let Some(t) = target {
                if let Some(res) = hit_in(ui, c, Id::new(("kfnav", key, dir > 0.)), Rect::from_center_size(a, vec2(14., 20.)), Sense::click()) {
                    if res.hovered() { col = Color32::WHITE; }
                    if res.clicked() { self.head = t; ui.ctx().request_repaint(); }
                }
            }
            let st = Stroke::new(1.5, col);
            c.p.line_segment([a + vec2(-2. * dir, -4.), a + vec2(2. * dir, 0.)], st);
            c.p.line_segment([a + vec2(2. * dir, 0.), a + vec2(-2. * dir, 4.)], st);
        }

        if let Some(res) = hit_in(ui, c, Id::new(("kf", key)), Rect::from_center_size(pos, vec2(16., 20.)), Sense::click()) {
            if res.clicked() {
                match here {
                    Some(i) => { times.remove(i); }
                    None => { times.push((head, value)); self.graph_sel = key; }
                }
                self.shown = None;
                ui.ctx().request_repaint();
            }
        }
        if here.is_some() {
            let r = 4.5;
            c.p.add(Shape::convex_polygon(vec![pos2(pos.x, pos.y - r), pos2(pos.x + r, pos.y), pos2(pos.x, pos.y + r), pos2(pos.x - r, pos.y)], BLUE, Stroke::NONE));
        } else {
            diamond(&c.p, pos, BLUE);
        }
    }

    /// A lone "Keyframe" row for sections whose fields share one keyframe.
    fn kf_row(&mut self, ui: &mut egui::Ui, c: &mut Cur, key: &'static str) {
        let h = 30.;
        let row = c.row(h);
        if c.seen(row) {
            if let Some(res) = hit_in(ui, &*c, Id::new(("kfsel", key)), Rect::from_min_size(c.at(12., 2.), vec2(c.w - 72., h - 4.)), Sense::click()) {
                if res.clicked() { self.graph_sel = key; ui.ctx().request_repaint(); }
            }
            if self.graph_sel == key {
                c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(3., h - 8.)), 1.5, ACCENT);
            }
            c.p.text(c.at(20., h / 2.), Align2::LEFT_CENTER, "Keyframe", sans(12.), if self.graph_sel == key { INK } else { dim() });
            let pos = c.at(c.w - 28., h / 2.);
            self.kf(ui, &*c, key, pos);
        }
        c.y += h;
    }

    /// Label + slider + value box (+ optional keyframe diamond).
    fn srow(&mut self, ui: &mut egui::Ui, c: &mut Cur, key: &'static str, label: &str, lo: f32, hi: f32, def: f32, dec: usize, unit: &str, track: Option<&[Color32]>, kf: Option<&'static str>) {
        let h = 36.;
        if c.seen(c.row(h)) {
            let ry = c.y + h / 2.;
            if let Some(k) = kf {
                if let Some(res) = hit_in(ui, &*c, Id::new(("kfsel", k)), Rect::from_min_size(c.at(12., 4.), vec2(80., h - 8.)), Sense::click()) {
                    if res.clicked() { self.graph_sel = k; ui.ctx().request_repaint(); }
                }
                if self.graph_sel == k {
                    c.p.rect_filled(Rect::from_min_size(c.at(10., 6.), vec2(3., h - 12.)), 1.5, ACCENT);
                }
            }
            let active_kf = kf.is_some_and(|k| self.graph_sel == k);
            c.p.text(pos2(c.x0 + 20., ry), Align2::LEFT_CENTER, label, sans(12.), if active_kf { INK } else { dim() });
            let (s0, s1, vx) = if kf.is_some() { (96., 180., c.w - 86.) } else { (106., 220., c.w - 44.) };
            let sr = Rect::from_min_size(pos2(c.x0 + s0, ry - 0.5), vec2(s1 - s0, 1.));
            let mut n = self.v(key, (def - lo) / (hi - lo));
            let origin = if lo < 0. && hi > 0. { -lo / (hi - lo) } else { 0. };
            slider2(ui, &c.p, key, sr, &mut n, origin, track, c.area);
            self.vals.insert(key, n);
            let mut real = lo + n * (hi - lo);
            if real.abs() < 0.5 / 10f32.powi(dec as i32) { real = 0.; }
            field(&c.p, Rect::from_center_size(pos2(c.x0 + vx, ry), vec2(56., 24.)), &format!("{:.*}{}", dec, real, unit));
            if let Some(k) = kf { let pos = pos2(c.x0 + c.w - 28., ry); self.kf(ui, &*c, k, pos); }
        }
        c.y += h;
    }

    fn toggle_row(&mut self, ui: &mut egui::Ui, c: &mut Cur, key: &'static str, label: &str, def: bool) {
        let h = 34.;
        if c.seen(c.row(h)) {
            c.p.text(c.at(20., h / 2.), Align2::LEFT_CENTER, label, sans(12.), INK);
            let on = self.v(key, if def { 1. } else { 0. }) > 0.5;
            let r = Rect::from_center_size(c.at(c.w - 40., h / 2.), vec2(36., 20.));
            if let Some(res) = hit_in(ui, &*c, Id::new(("tg", key)), r, Sense::click()) {
                if res.clicked() { self.vals.insert(key, if on { 0. } else { 1. }); }
            }
            c.p.rect_filled(r, 10., if on { rgba(74, 125, 230, 210) } else { white(26) });
            c.p.rect_stroke(r, 10., Stroke::new(1., white(40)), StrokeKind::Inside);
            let kx = if on { r.right() - 10. } else { r.left() + 10. };
            c.p.circle_filled(pos2(kx, r.center().y), 7., Color32::WHITE);
        }
        c.y += h;
    }

    fn chips(&mut self, ui: &mut egui::Ui, c: &mut Cur, key: &'static str, items: &[&str], w: f32) {
        let h = 34.;
        if c.seen(c.row(h)) {
            let cur = self.v(key, 0.) as usize;
            for (i, name) in items.iter().enumerate() {
                let r = Rect::from_min_size(c.at(16. + (w + 6.) * i as f32, 5.), vec2(w, 24.));
                if let Some(res) = hit_in(ui, &*c, Id::new((key, i)), r, Sense::click()) {
                    if res.clicked() { self.vals.insert(key, i as f32); }
                }
                let on = i == cur;
                c.p.rect_filled(r, 12., if on { rgba(74, 125, 230, 170) } else { white(14) });
                c.p.rect_stroke(r, 12., Stroke::new(1., white(if on { 70 } else { 30 })), StrokeKind::Inside);
                c.p.text(r.center(), Align2::CENTER_CENTER, name, sans(11.5), if on { Color32::WHITE } else { dim() });
            }
        }
        c.y += h;
    }

    // ---- tab 0: Transform ----

    fn tab_transform(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if self.section(ui, c, 0, "Transform", 0) {
            for (label, key, vkey, lo, hi) in [
                ("Position X", "kf.x", "t.x", -960f32, 960f32),
                ("Position Y", "kf.y", "t.y", -540f32, 540f32),
            ] {
                let h = 36.;
                if c.seen(c.row(h)) {
                    if let Some(res) = hit_in(ui, &*c, Id::new(("kfsel", key)), Rect::from_min_size(c.at(12., 4.), vec2(c.w - 64., h - 8.)), Sense::click()) {
                        if res.clicked() { self.graph_sel = key; ui.ctx().request_repaint(); }
                    }
                    if self.graph_sel == key {
                        c.p.rect_filled(Rect::from_min_size(c.at(10., 6.), vec2(3., h - 12.)), 1.5, ACCENT);
                    }
                    c.p.text(c.at(20., h / 2.), Align2::LEFT_CENTER, label, sans(12.), if self.graph_sel == key { INK } else { dim() });
                    let val = lo + self.v(vkey, 0.5) * (hi - lo);
                    field(&c.p, Rect::from_center_size(c.at(c.w - 86., h / 2.), vec2(56., 24.)), &format!("{:.0} px", if val.abs() < 0.5 { 0. } else { val }));
                    let pos = c.at(c.w - 28., h / 2.);
                    self.kf(ui, &*c, key, pos);
                }
                c.y += h;
            }
            self.srow(ui, c, "t.scale", "Scale", 0., 200., 100., 0, "%", None, Some("kf.scale"));
            self.srow(ui, c, "t.rot", "Rotation", 0., 360., 0., 0, "\u{00B0}", None, Some("kf.rot"));
            self.srow(ui, c, "t.op", "Opacity", 0., 100., 100., 0, "%", None, Some("kf.op"));
            c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
            c.y += 8.;
        }
        if self.section(ui, c, 1, "Crop", 0) {
            self.kf_row(ui, c, "kf.crop");
            let h = 124.;
            if c.seen(c.row(h)) {
                let (cx, cy) = (c.x0 + c.w / 2., c.y + h / 2.);
                if self.v("link.crop", 0.) > 0.5 {
                    let st = Stroke::new(1.2, rgba(74, 125, 230, 180));
                    c.p.line_segment([pos2(cx, cy - 34.), pos2(cx, cy + 34.)], st);
                    c.p.line_segment([pos2(cx - 53., cy), pos2(cx + 53., cy)], st);
                }
                for (dx, dy, cap) in [(0., -46., "Top"), (-92., 0., "Left"), (92., 0., "Right"), (0., 46., "Bottom")] {
                    field2(&c.p, Rect::from_center_size(pos2(cx + dx, cy + dy), vec2(78., 24.)), cap, "0");
                }
                self.link_btn(ui, &*c, "link.crop", pos2(cx, cy));
            }
            c.y += h + 6.;
        }
        if self.section(ui, c, 2, "Distort", 0) {
            self.kf_row(ui, c, "kf.distort");
            // four corner pins; the centre link ties opposite corners together
            let h = 130.;
            if c.seen(c.row(h)) {
                let (cx, cy) = (c.x0 + c.w / 2., c.y + h / 2.);
                if self.v("link.dist", 0.) > 0.5 {
                    let st = Stroke::new(1.2, rgba(74, 125, 230, 180));
                    c.p.line_segment([pos2(cx - 64., cy - 46.), pos2(cx + 64., cy + 46.)], st);
                    c.p.line_segment([pos2(cx + 64., cy - 46.), pos2(cx - 64., cy + 46.)], st);
                }
                for (dx, dy, cap) in [(-100., -46., "TL"), (100., -46., "TR"), (-100., 46., "BL"), (100., 46., "BR")] {
                    field2(&c.p, Rect::from_center_size(pos2(cx + dx, cy + dy), vec2(70., 24.)), cap, "0, 0");
                }
                self.link_btn(ui, &*c, "link.dist", pos2(cx, cy));
            }
            c.y += h + 6.;
            self.srow(ui, c, "d.skx", "Skew X", -100., 100., 0., 0, "", None, None);
            self.srow(ui, c, "d.sky", "Skew Y", -100., 100., 0., 0, "", None, None);
        }
        c.y += 10.;
    }

    // ---- tab 1: Color ----

    fn tab_color(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        self.color_basic(ui, c);
        c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
        c.y += 8.;
        self.color_wheels(ui, c);
        c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
        c.y += 8.;
        self.color_hsl(ui, c);
        c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
        c.y += 8.;
        self.color_curves(ui, c);
        c.y += 10.;
    }

    fn color_basic(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if self.section(ui, c, 3, "Light", 2) {
            self.srow(ui, c, "c.exp", "Exposure", -100., 100., 0., 1, "", None, None);
            self.srow(ui, c, "c.con", "Contrast", -100., 100., 0., 1, "", None, None);
            self.srow(ui, c, "c.bri", "Brightness", -100., 100., 0., 1, "", None, None);
            self.srow(ui, c, "c.hi", "Highlights", -100., 100., 0., 1, "", None, None);
            self.srow(ui, c, "c.blk", "Black Point", -100., 100., 0., 1, "", None, None);
            self.srow(ui, c, "c.sh", "Shadows", -100., 100., 0., 1, "", None, None);
        }
        if self.section(ui, c, 4, "Color", 2) {
            let warm = [hsv(0.6, 0.7, 0.95), hsv(0.12, 0.8, 0.98)];
            let tint = [hsv(0.33, 0.7, 0.85), hsv(0.85, 0.7, 0.9)];
            self.srow(ui, c, "c.temp", "Temperature", -100., 100., 0., 1, "", Some(&warm[..]), None);
            self.srow(ui, c, "c.tint", "Tint", -100., 100., 0., 1, "", Some(&tint[..]), None);
            self.srow(ui, c, "c.sat", "Saturation", -100., 100., 0., 1, "", None, None);
            self.srow(ui, c, "c.vib", "Vibrance", -100., 100., 0., 1, "", None, None);
        }
        if self.section(ui, c, 5, "Look", 0) {
            let h = 38.;
            if c.seen(c.row(h)) {
                c.p.text(c.at(20., h / 2.), Align2::LEFT_CENTER, "LUT", sans(12.), dim());
                dropdown(&c.p, Rect::from_min_size(c.at(106., 7.), vec2(c.w - 122., 24.)), "None");
            }
            c.y += h;
            self.srow(ui, c, "c.mix", "Intensity", 0., 100., 100., 1, " %", None, None);
        }
    }

    fn color_wheels(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if self.section(ui, c, 6, "Color Wheels", 3) {
            let (cw, ch, rad) = ((c.w - 28.) / 2., 186., 52.);
            for (i, &(name, kx, ky, kl)) in WHEELS.iter().enumerate() {
                let (col, row) = ((i % 2) as f32, (i / 2) as f32);
                let (x0, y0) = (c.x0 + 14. + col * cw, c.y + row * ch);
                let ctr = pos2(x0 + cw / 2., y0 + 24. + rad);
                if !c.seen(Rect::from_min_size(pos2(x0, y0), vec2(cw, ch))) { continue; }
                c.p.text(pos2(x0 + cw / 2., y0 + 10.), Align2::CENTER_CENTER, name, sans(12.), INK);
                if let Some(res) = hit_in(ui, &*c, Id::new(("wheel", i)), Rect::from_center_size(ctr, vec2(rad * 2., rad * 2.)), Sense::click_and_drag()) {
                    if res.double_clicked() { self.vals.insert(kx, 0.); self.vals.insert(ky, 0.); }
                    else if res.dragged() || res.clicked() {
                        if let Some(pt) = res.interact_pointer_pos() {
                            let mut d = (pt - ctr) / (rad * 0.82);
                            if d.length() > 1. { d = d / d.length(); }
                            self.vals.insert(kx, d.x);
                            self.vals.insert(ky, d.y);
                        }
                    }
                }
                let (tx, ty) = (self.v(kx, 0.), self.v(ky, 0.));
                let h = vec2(ease(ui.ctx(), Id::new(("ease.w", kx)), tx), ease(ui.ctx(), Id::new(("ease.w", ky)), ty));
                grade_wheel(&c.p, ctr, rad, h);
                let amount = (vec2(tx, ty).length() * 100.).round();
                let deg = if amount == 0. { 0. } else { (wheel_hue(vec2(tx, ty)) * 360.).round() % 360. };
                c.p.text(pos2(x0 + cw / 2., y0 + 24. + rad * 2. + 14.), Align2::CENTER_CENTER, format!("{deg}\u{00B0} \u{00B7} {amount}"), sans(11.), dim());
                let sr = Rect::from_min_size(pos2(x0 + 14., y0 + 24. + rad * 2. + 34.), vec2(cw - 28., 1.));
                let mut n = self.v(kl, 0.5);
                let shade = [Color32::from_gray(8), Color32::from_gray(118), Color32::from_gray(236)];
                slider2(ui, &c.p, kl, sr, &mut n, 0.5, Some(&shade[..]), c.area);
                self.vals.insert(kl, n);
            }
            c.y += ch * 2.;
        }
    }

    fn color_hsl(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if !self.section(ui, c, 7, "HSL", 4) { return; }
        // swatch 0 is "all colours", then one per hue band
        let h = 44.;
        let sel = (self.v("hsl.sel", 0.) as usize).min(8);
        if c.seen(c.row(h)) {
            let step = (c.w - 28.) / 9.;
            for i in 0..9usize {
                let ctr = c.at(14. + step * (i as f32 + 0.5), h / 2.);
                if let Some(res) = hit_in(ui, &*c, Id::new(("hslchip", i)), Rect::from_center_size(ctr, vec2(step, 28.)), Sense::click()) {
                    if res.clicked() { self.vals.insert("hsl.sel", i as f32); }
                }
                if i == 0 {
                    let mut m = egui::Mesh::default();
                    m.colored_vertex(ctr, Color32::WHITE);
                    for k in 0..=36 {
                        let t = k as f32 / 36.;
                        m.colored_vertex(ctr + egui::Vec2::angled(t * std::f32::consts::TAU) * 10., hsv(t, 0.85, 0.95));
                    }
                    for k in 0..36u32 { m.add_triangle(0, 1 + k, 2 + k); }
                    c.p.add(m);
                } else {
                    let (r, g, b) = HSL_BANDS[i - 1].1;
                    c.p.circle_filled(ctr, 10., Color32::from_rgb(r, g, b));
                }
                if i == sel { c.p.circle_stroke(ctr, 13., Stroke::new(2., Color32::WHITE)); }
            }
        }
        c.y += h;

        let rainbow: Vec<Color32> = (0..=12).map(|i| hsv(i as f32 / 12., 0.75, 0.95)).collect();
        let hue = if sel == 0 { 0. } else { HSL_BANDS[sel - 1].0 };
        let hue_track = if sel == 0 { rainbow } else { (0..=4).map(|i| hsv(hue + (i as f32 - 2.) * 0.06, 0.75, 0.95)).collect() };
        let sat = [Color32::from_gray(100), hsv(hue, 0.75, 0.95)];
        let lum = [Color32::BLACK, Color32::from_gray(128), Color32::WHITE];
        let keys = HSL_KEYS[sel];
        self.hsl_row(ui, c, keys[0], "Hue", &hue_track);
        self.hsl_row(ui, c, keys[1], "Saturation", &sat);
        self.hsl_row(ui, c, keys[2], "Lightness", &lum);
    }

    /// Label and value on top, full-width gradient slider underneath.
    fn hsl_row(&mut self, ui: &mut egui::Ui, c: &mut Cur, key: &'static str, label: &str, track: &[Color32]) {
        let h = 60.;
        if c.seen(c.row(h)) {
            c.p.text(c.at(18., 16.), Align2::LEFT_CENTER, label, sans(13.), INK);
            let mut n = self.v(key, 0.5);
            let sr = Rect::from_min_size(c.at(18., 43.), vec2(c.w - 36., 1.));
            slider2(ui, &c.p, key, sr, &mut n, 0.5, Some(track), c.area);
            self.vals.insert(key, n);
            field(&c.p, Rect::from_min_size(c.at(c.w - 74., 4.), vec2(58., 24.)), &if key.ends_with(".h") { format!("{}\u{00B0}", ((n - 0.5) * 360.).round() as i32) } else { format!("{}", (n * 200. - 100.).round() as i32) });
        }
        c.y += h;
    }

    fn color_curves(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if self.section(ui, c, 8, "Curves", 2) {
            self.chips(ui, c, "cv.ch", &["RGB", "Red", "Green", "Blue"], 62.);
            let (bw, bh) = (c.w - 32., 176.);
            let b = Rect::from_min_size(c.at(16., 4.), vec2(bw, bh));
            if c.seen(b) {
                let p = &c.p;
                p.rect_filled(b, 8., rgba(0, 0, 0, 60));
                p.rect_stroke(b, 8., Stroke::new(1., white(30)), StrokeKind::Inside);
                let inner = b.shrink(10.);
                // fake histogram
                let n = 40;
                for i in 0..n {
                    let t = i as f32;
                    let v = 0.25 + 0.75 * ((t * 0.4).sin() * (t * 0.17 + 1.).cos()).abs();
                    let x = inner.left() + inner.width() * (i as f32 + 0.5) / n as f32;
                    p.line_segment([pos2(x, inner.bottom()), pos2(x, inner.bottom() - inner.height() * 0.6 * v)], Stroke::new(inner.width() / n as f32 * 0.7, white(11)));
                }
                for k in 1..4 {
                    let f = k as f32 / 4.;
                    p.line_segment([pos2(inner.left() + inner.width() * f, inner.top()), pos2(inner.left() + inner.width() * f, inner.bottom())], Stroke::new(1., white(14)));
                    p.line_segment([pos2(inner.left(), inner.top() + inner.height() * f), pos2(inner.right(), inner.top() + inner.height() * f)], Stroke::new(1., white(14)));
                }
                p.line_segment([inner.left_bottom(), inner.right_top()], Stroke::new(1., white(34)));
                let col = match self.v("cv.ch", 0.) as usize { 1 => rgba(255, 90, 90, 255), 2 => rgba(90, 220, 130, 255), 3 => rgba(100, 150, 255, 255), _ => Color32::WHITE };
                let f = |t: f32| pos2(inner.left() + t * inner.width(), inner.bottom() - (t - 0.09 * (std::f32::consts::TAU * t).sin()) * inner.height());
                let pts: Vec<Pos2> = (0..=48).map(|i| f(i as f32 / 48.)).collect();
                p.add(Shape::line(pts, Stroke::new(1.8, col)));
                for t in [0., 0.25, 0.5, 0.75, 1.] {
                    p.circle(f(t), 4., col, Stroke::new(1.2, rgba(0, 0, 0, 160)));
                }
            }
            c.y += bh + 14.;
        }
        if self.section(ui, c, 9, "Levels", 0) {
            self.srow(ui, c, "lv.black", "Black", 0., 255., 0., 0, "", None, None);
            self.srow(ui, c, "lv.gamma", "Gamma", 0.1, 3., 1., 2, "", None, None);
            self.srow(ui, c, "lv.white", "White", 0., 255., 255., 0, "", None, None);
        }
    }

    // ---- tab 2: Effects ----

    fn tab_effects(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if self.section(ui, c, 10, "Effects", 0) {
            self.chips(ui, c, "e.cat", &["All", "Blur", "Light", "Stylize"], 62.);
            let (tw, th, gap) = ((c.w - 32. - 10.) / 2., 80., 10.);
            let sel = self.v("e.sel", 0.) as usize;
            for (i, name) in EFFECTS.iter().enumerate() {
                let (col, row) = ((i % 2) as f32, (i / 2) as f32);
                let r = Rect::from_min_size(c.at(16. + col * (tw + gap), 4. + row * (th + gap)), vec2(tw, th));
                if !c.seen(r) { continue; }
                if let Some(res) = hit_in(ui, &*c, Id::new(("fx", i)), r, Sense::click()) {
                    if res.clicked() { self.vals.insert("e.sel", i as f32); self.vals.insert(compose::FX_ON[i], 1.); }
                }
                c.p.rect_filled(r, 8., white(10));
                c.p.rect_stroke(r, 8., Stroke::new(if i == sel { 1.8 } else { 1. }, if i == sel { ACCENT } else { white(30) }), StrokeKind::Inside);
                let (a, b) = thumb(i + 2);
                grad_rrect(&c.p, Rect::from_min_size(r.min + vec2(4., 4.), vec2(tw - 8., th - 28.)), 5., a, b);
                c.p.text(r.left_bottom() + vec2(8., -11.), Align2::LEFT_CENTER, name, sans(11.5), INK);
                if self.v(compose::FX_ON[i], 0.) > 0.5 { c.p.circle_filled(r.right_top() + vec2(-10., 10.), 4., ACCENT); }
            }
            c.y += 4. + 4. * (th + gap);
        }
        if self.section(ui, c, 11, "Applied", 0) {
            let sel = (self.v("e.sel", 0.) as usize).min(EFFECTS.len() - 1);
            let on = self.v(compose::FX_ON[sel], 0.) > 0.5;
            let h = 40.;
            if c.seen(c.row(h)) {
                let r = Rect::from_min_size(c.at(16., 5.), vec2(c.w - 32., 30.));
                c.p.rect_filled(r, 7., white(12));
                c.p.rect_stroke(r, 7., Stroke::new(1., white(30)), StrokeKind::Inside);
                eye(&c.p, r.left_center() + vec2(18., 0.), if on { INK } else { dim() });
                c.p.text(r.left_center() + vec2(38., 0.), Align2::LEFT_CENTER, if on { EFFECTS[sel].to_string() } else { format!("{} (off)", EFFECTS[sel]) }, sans(12.), if on { INK } else { dim() });
                c.p.text(r.right_center() - vec2(14., 0.), Align2::CENTER_CENTER, "\u{00D7}", sans(16.), dim());
                // eye toggles the effect, the cross removes it
                if let Some(res) = hit_in(ui, &*c, Id::new(("fxeye", sel)), Rect::from_center_size(r.left_center() + vec2(18., 0.), vec2(26., 26.)), Sense::click()) {
                    if res.clicked() { self.vals.insert(compose::FX_ON[sel], if on { 0. } else { 1. }); }
                }
                if let Some(res) = hit_in(ui, &*c, Id::new(("fxdel", sel)), Rect::from_center_size(r.right_center() - vec2(14., 0.), vec2(26., 26.)), Sense::click()) {
                    if res.clicked() { self.vals.insert(compose::FX_ON[sel], 0.); }
                }
            }
            c.y += h;
            self.srow(ui, c, compose::FX_AMOUNT[sel], "Amount", 0., 100., 40., 0, " %", None, None);
            self.srow(ui, c, compose::FX_RADIUS[sel], "Radius", 0., 50., 12., 0, " px", None, None);
        }
        c.y += 10.;
    }

    // ---- tab 3: Sound ----

    fn tab_sound(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if self.section(ui, c, 12, "Volume", 0) {
            self.srow(ui, c, "s.vol", "Volume", -60., 12., 0., 1, " dB", None, Some("kf.vol"));
            self.srow(ui, c, "s.pan", "Pan", -100., 100., 0., 0, "", None, Some("kf.pan"));
        }
        if self.section(ui, c, 13, "Fade", 0) {
            self.srow(ui, c, "s.fin", "Fade In", 0., 10., 0., 1, " s", None, None);
            self.srow(ui, c, "s.fout", "Fade Out", 0., 10., 0., 1, " s", None, None);
        }
        if self.section(ui, c, 14, "Equalizer", 0) {
            let h = 132.;
            if c.seen(c.row(h)) {
                let step = (c.w - 32.) / 5.;
                for (i, &(key, lab)) in EQ.iter().enumerate() {
                    let cx = c.x0 + 16. + step * (i as f32 + 0.5);
                    let (y0, y1) = (c.y + 12., c.y + 96.);
                    let mut n = self.v(key, 0.5);
                    if let Some(res) = hit_in(ui, &*c, Id::new(("eq", i)), Rect::from_min_max(pos2(cx - 14., y0 - 6.), pos2(cx + 14., y1 + 6.)), Sense::click_and_drag()) {
                        if res.dragged() || res.clicked() {
                            if let Some(pt) = res.interact_pointer_pos() { n = (1. - (pt.y - y0) / (y1 - y0)).clamp(0., 1.); }
                        }
                    }
                    self.vals.insert(key, n);
                    let ky = y1 - (y1 - y0) * ease(ui.ctx(), Id::new(("ease.eq", i)), n);
                    let mid = (y0 + y1) / 2.;
                    c.p.line_segment([pos2(cx, y0), pos2(cx, y1)], Stroke::new(3., white(40)));
                    c.p.line_segment([pos2(cx, mid.min(ky)), pos2(cx, mid.max(ky))], Stroke::new(3., ACCENT));
                    c.p.line_segment([pos2(cx - 6., mid), pos2(cx + 6., mid)], Stroke::new(1., white(60)));
                    c.p.circle(pos2(cx, ky), 7., Color32::WHITE, Stroke::new(1., white(80)));
                    c.p.text(pos2(cx, c.y + 112.), Align2::CENTER_CENTER, lab, sans(10.5), dim());
                    c.p.text(pos2(cx, c.y + 124.), Align2::CENTER_CENTER, "Hz", sans(9.5), rgba(236, 239, 243, 90));
                }
            }
            c.y += h;
        }
        if self.section(ui, c, 15, "Enhance", 0) {
            self.toggle_row(ui, c, "s.nr", "Noise reduction", false);
            self.toggle_row(ui, c, "s.ve", "Voice enhance", false);
            self.toggle_row(ui, c, "s.nm", "Normalize", true);
        }
        c.y += 10.;
    }

    // ---- tab 4: Text ----

    fn tab_text(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if self.section(ui, c, 16, "Text", 0) {
            self.kf_row(ui, c, "kf.text");
            let box_h = 70.;
            if c.seen(c.row(box_h + 12.)) {
                let r = Rect::from_min_size(c.at(16., 4.), vec2(c.w - 32., box_h));
                c.p.rect_filled(r, 8., rgba(0, 0, 0, 52));
                c.p.rect_stroke(r, 8., Stroke::new(1., white(40)), StrokeKind::Inside);
                c.p.text(r.left_top() + vec2(12., 12.), Align2::LEFT_TOP, "Enter text\u{2026}", sans(13.), rgba(236, 239, 243, 110));
            }
            c.y += box_h + 12.;
            // font + size
            if c.seen(c.row(38.)) {
                dropdown(&c.p, Rect::from_min_size(c.at(16., 6.), vec2(170., 26.)), "Segoe UI");
                field(&c.p, Rect::from_min_size(c.at(196., 6.), vec2(56., 26.)), "48");
                c.p.text(c.at(268., 19.), Align2::CENTER_CENTER, "pt", sans(11.), dim());
            }
            c.y += 38.;
            // style + alignment buttons
            let h = 40.;
            if c.seen(c.row(h)) {
                for (i, (key, glyph)) in [("t.b", "B"), ("t.i", "I"), ("t.u", "U")].into_iter().enumerate() {
                    let r = Rect::from_min_size(c.at(16. + 34. * i as f32, 6.), vec2(30., 28.));
                    let on = self.v(key, 0.) > 0.5;
                    if let Some(res) = hit_in(ui, &*c, Id::new(("sty", key)), r, Sense::click()) {
                        if res.clicked() { self.vals.insert(key, if on { 0. } else { 1. }); }
                    }
                    c.p.rect_filled(r, 6., white(if on { 40 } else { 12 }));
                    c.p.rect_stroke(r, 6., Stroke::new(1., white(30)), StrokeKind::Inside);
                    c.p.text(r.center(), Align2::CENTER_CENTER, glyph, if i == 0 { semibold(13.) } else { sans(13.) }, INK);
                    if i == 2 { c.p.line_segment([r.center() + vec2(-4., 8.), r.center() + vec2(4., 8.)], Stroke::new(1.2, INK)); }
                }
                let al = self.v("t.al", 0.) as usize;
                for i in 0..3usize {
                    let r = Rect::from_min_size(c.at(c.w - 16. - 30. * (3 - i) as f32 - 4. * (2 - i) as f32, 6.), vec2(30., 28.));
                    if let Some(res) = hit_in(ui, &*c, Id::new(("al", i)), r, Sense::click()) {
                        if res.clicked() { self.vals.insert("t.al", i as f32); }
                    }
                    c.p.rect_filled(r, 6., white(if al == i { 40 } else { 12 }));
                    c.p.rect_stroke(r, 6., Stroke::new(1., white(30)), StrokeKind::Inside);
                    align_icon(&c.p, r.center(), i, INK);
                }
            }
            c.y += h;
        }
        if self.section(ui, c, 17, "Appearance", 0) {
            let h = 42.;
            if c.seen(c.row(h)) {
                c.p.text(c.at(20., h / 2.), Align2::LEFT_CENTER, "Color", sans(12.), dim());
                let sel = self.v("t.col", 0.) as usize;
                for (i, &(r, g, b)) in SWATCH.iter().enumerate() {
                    let ctr = c.at(88. + 26. * i as f32, h / 2.);
                    if let Some(res) = hit_in(ui, &*c, Id::new(("sw", i)), Rect::from_center_size(ctr, vec2(22., 22.)), Sense::click()) {
                        if res.clicked() { self.vals.insert("t.col", i as f32); }
                    }
                    c.p.circle(ctr, 8., Color32::from_rgb(r, g, b), Stroke::new(1., white(60)));
                    if i == sel { c.p.circle_stroke(ctr, 11., Stroke::new(1.5, white(190))); }
                }
            }
            c.y += h;
            if c.seen(c.row(38.)) {
                c.p.text(c.at(20., 19.), Align2::LEFT_CENTER, "Hex", sans(12.), dim());
                let (r, g, b) = SWATCH[(self.v("t.col", 0.) as usize).min(7)];
                field(&c.p, Rect::from_min_size(c.at(106., 6.), vec2(96., 26.)), &format!("#{:02X}{:02X}{:02X}", r, g, b));
            }
            c.y += 38.;
            self.srow(ui, c, "x.op", "Opacity", 0., 100., 100., 0, " %", None, None);
            self.srow(ui, c, "x.sp", "Spacing", -10., 50., 0., 0, "", None, None);
            self.srow(ui, c, "x.lh", "Line height", 50., 200., 100., 0, " %", None, None);
        }
        if self.section(ui, c, 18, "Style", 0) {
            self.toggle_row(ui, c, "t.outline", "Outline", false);
            self.toggle_row(ui, c, "t.shadow", "Shadow", true);
            self.toggle_row(ui, c, "t.bg", "Background", false);
        }
        c.y += 10.;
    }
}
