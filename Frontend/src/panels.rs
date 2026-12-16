// Right-hand inspector: one page per bottom-toolbar tab.
// 0 Transform, 1 Color, 2 Effects (fxtab.rs), 3 Sound (soundtab.rs), 4 Text (texttab.rs).
// Every control edits the selected clip and reaches the picture, or the exported sound,
// through `inspect.rs`. Values are typed by clicking the value box.
use super::*;
use crate::inspect::{self as ins, P};

pub(crate) const BLUE: Color32 = Color32::from_rgb(120, 160, 255);

// (hue, swatch colour) for each HSL band
pub(crate) const HSL_BANDS: [(f32, (u8, u8, u8)); 8] = [
    (0.0, (239, 68, 68)), (0.07, (249, 115, 22)), (0.13, (234, 179, 8)), (0.39, (34, 197, 94)),
    (0.52, (6, 182, 212)), (0.60, (59, 130, 246)), (0.72, (139, 92, 246)), (0.91, (236, 72, 153)),
];

/// Where the next row goes. `y` already includes the scroll offset.
pub(crate) struct Cur { pub p: egui::Painter, pub area: Rect, pub y: f32, pub x0: f32, pub w: f32 }
impl Cur {
    pub fn seen(&self, r: Rect) -> bool { r.intersects(self.area) }
    pub fn row(&self, h: f32) -> Rect { Rect::from_min_size(pos2(self.x0, self.y), vec2(self.w, h)) }
    pub fn at(&self, x: f32, dy: f32) -> Pos2 { pos2(self.x0 + x, self.y + dy) }
}

/// What a dropdown list writes to when an entry is picked.
pub(crate) enum PopupFor { Value(&'static str), Font }
/// An open dropdown list, drawn above everything else by `inspector`.
pub(crate) struct Popup { pub target: PopupFor, pub anchor: Rect, pub items: Vec<String>, pub current: usize, pub fresh: bool }

/// The first number in `s` (units, commas and spaces are ignored).
pub(crate) fn parse_num(s: &str) -> Option<f32> {
    let t: String = s.chars().filter(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | ',' | 'e' | 'E')).map(|c| if c == ',' { '.' } else { c }).collect();
    t.parse::<f32>().ok().filter(|v| v.is_finite())
}


// ---- small drawing helpers ---------------------------------------------------

pub(crate) fn hsv(h: f32, s: f32, v: f32) -> Color32 {
    let h = h.rem_euclid(1.) * 6.;
    let i = h.floor();
    let f = h - i;
    let (p, q, t) = (v * (1. - s), v * (1. - s * f), v * (1. - s * (1. - f)));
    let (r, g, b) = match i as i32 { 0 => (v, t, p), 1 => (q, v, p), 2 => (p, v, t), 3 => (p, q, v), 4 => (t, p, v), _ => (v, p, q) };
    Color32::from_rgb((r * 255.) as u8, (g * 255.) as u8, (b * 255.) as u8)
}

/// Horizontal multi-stop gradient.
pub(crate) fn grad_multi(p: &egui::Painter, r: Rect, cols: &[Color32]) {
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

pub(crate) fn chev(p: &egui::Painter, c: Pos2, open: bool, col: Color32) {
    let st = Stroke::new(1.5_f32, col);
    if open {
        p.line_segment([pos2(c.x - 4., c.y - 2.), pos2(c.x, c.y + 2.)], st);
        p.line_segment([pos2(c.x, c.y + 2.), pos2(c.x + 4., c.y - 2.)], st);
    } else {
        p.line_segment([pos2(c.x - 2., c.y - 4.), pos2(c.x + 2., c.y)], st);
        p.line_segment([pos2(c.x + 2., c.y), pos2(c.x - 2., c.y + 4.)], st);
    }
}

/// Dark rounded value box with a thin light border.
pub(crate) fn field(p: &egui::Painter, r: Rect, s: &str) {
    p.rect_filled(r, 6., rgba(0, 0, 0, 52));
    p.rect_stroke(r, 6., Stroke::new(1.0_f32, white(40)), StrokeKind::Inside);
    p.text(r.center(), Align2::CENTER_CENTER, s, sans(12.), INK);
}

/// Same box with a caption on the left and the value on the right.
pub(crate) fn field2(p: &egui::Painter, r: Rect, cap: &str, val: &str) {
    p.rect_filled(r, 6., rgba(0, 0, 0, 52));
    p.rect_stroke(r, 6., Stroke::new(1.0_f32, white(40)), StrokeKind::Inside);
    p.text(r.left_center() + vec2(9., 0.), Align2::LEFT_CENTER, cap, sans(11.), dim());
    p.text(r.right_center() - vec2(9., 0.), Align2::RIGHT_CENTER, val, sans(12.), INK);
}

pub(crate) fn dropdown(p: &egui::Painter, r: Rect, s: &str) {
    p.rect_filled(r, 6., rgba(0, 0, 0, 52));
    p.rect_stroke(r, 6., Stroke::new(1.0_f32, white(40)), StrokeKind::Inside);
    p.text(r.left_center() + vec2(10., 0.), Align2::LEFT_CENTER, s, sans(12.), INK);
    chev(p, r.right_center() - vec2(14., 0.), true, dim());
}

pub(crate) fn auto_btn(p: &egui::Painter, c: Pos2) {
    let r = Rect::from_center_size(c, vec2(50., 22.));
    p.rect_filled(r, 6., rgba(74, 125, 230, 150));
    p.rect_stroke(r, 6., Stroke::new(1.0_f32, white(55)), StrokeKind::Inside);
    star(p, r.left_center() + vec2(14., 0.), 5., Color32::WHITE);
    p.text(r.center() + vec2(7., 0.), Align2::CENTER_CENTER, "Auto", sans(11.), Color32::WHITE);
}

pub(crate) fn hit_in(ui: &mut egui::Ui, c: &Cur, id: Id, r: Rect, sense: Sense) -> Option<Response> {
    let v = r.intersect(c.area);
    if v.width() <= 0. || v.height() <= 0. { return None; }
    let res = ui.interact(v, id, sense);
    if res.hovered() { ui.ctx().set_cursor_icon(CursorIcon::PointingHand); }
    Some(res)
}

/// Weighted follow: glides toward `target`, quick to start and soft to settle.
pub(crate) fn ease(ctx: &egui::Context, id: Id, target: f32) -> f32 {
    let dt = ctx.input(|i| i.stable_dt.min(0.05));
    let prev = ctx.data(|d| d.get_temp::<f32>(id)).unwrap_or(target);
    let mut now = prev + (target - prev) * (1. - (-20. * dt).exp()); // higher = snappier
    if (target - now).abs() < 0.001 { now = target; } else { ctx.request_repaint(); }
    ctx.data_mut(|d| d.insert_temp(id, now));
    now
}

/// Slider whose fill starts at `origin` (0 = left, 0.5 = centre for +/- values); optional gradient track.
pub(crate) fn slider2(ui: &mut egui::Ui, p: &egui::Painter, id: &'static str, rect: Rect, v: &mut f32, origin: f32, track: Option<&[Color32]>, area: Rect) {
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
            p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(3.0_f32, white(40)));
            let x0 = rect.left() + rect.width() * origin;
            let x1 = rect.left() + rect.width() * shown;
            p.line_segment([pos2(x0.min(x1), y), pos2(x0.max(x1), y)], Stroke::new(3.0_f32, ACCENT));
            if origin > 0. { p.line_segment([pos2(x0, y - 4.), pos2(x0, y + 4.)], Stroke::new(1.0_f32, white(70))); }
        }
    }
    p.circle(pos2(rect.left() + rect.width() * shown, y), 8., Color32::WHITE, Stroke::new(1.0_f32, white(80)));
}

/// Hue (0..1) at a screen-space direction.
pub(crate) fn wheel_hue(d: egui::Vec2) -> f32 { (d.y.atan2(d.x) / std::f32::consts::TAU + 100. / 360.).rem_euclid(1.) }

pub(crate) fn grade_wheel(p: &egui::Painter, ctr: Pos2, r: f32, h: egui::Vec2) {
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
    p.circle_stroke(ctr, r, Stroke::new(1.2_f32, white(55)));

    // puck: filled with the picked colour, white ring, soft shadow
    let at = ctr + h * r * 0.82;
    let fill = if h.length() < 0.02 { Color32::from_rgb(150, 152, 160) } else { hsv(wheel_hue(h), 0.25 + 0.5 * h.length().min(1.), 1.) };
    p.circle_filled(at + vec2(0., 2.), 11., rgba(0, 0, 0, 70));
    p.circle(at, 8.5, fill, Stroke::new(2.5_f32, Color32::WHITE));
}

pub(crate) fn align_icon(p: &egui::Painter, c: Pos2, kind: usize, col: Color32) {
    let st = Stroke::new(1.5_f32, col);
    for (k, &len) in [10f32, 6., 10., 6.].iter().enumerate() {
        let y = c.y - 5.5 + k as f32 * 3.6;
        let (x0, x1) = match kind { 0 => (c.x - 6., c.x - 6. + len), 1 => (c.x - len / 2., c.x + len / 2.), _ => (c.x + 6. - len, c.x + 6.) };
        p.line_segment([pos2(x0, y), pos2(x1, y)], st);
    }
}

pub(crate) fn capsule(c: Pos2, len: f32, wid: f32, ang: f32) -> Vec<Pos2> {
    let (hl, r) = (len / 2. - wid / 2., wid / 2.);
    let (ca, sa) = (ang.cos(), ang.sin());
    let rot = |x: f32, y: f32| pos2(c.x + x * ca - y * sa, c.y + x * sa + y * ca);
    let mut pts = Vec::new();
    for k in 0..=8 { let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * k as f32 / 8.; pts.push(rot(hl + r * a.cos(), r * a.sin())); }
    for k in 0..=8 { let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * k as f32 / 8.; pts.push(rot(-hl + r * a.cos(), r * a.sin())); }
    pts
}

/// Chain-link icon: links overlap when linked, pull apart when not.
pub(crate) fn link_icon(p: &egui::Painter, c: Pos2, col: Color32, linked: bool) {
    let ang = -0.62f32;
    let off = if linked { 4.5 } else { 8. };
    let d = vec2(ang.cos(), ang.sin()) * off;
    let st = Stroke::new(1.7_f32, col);
    p.add(Shape::closed_line(capsule(c - d, 13., 8., ang), st));
    p.add(Shape::closed_line(capsule(c + d, 13., 8., ang), st));
}

pub(crate) fn eye(p: &egui::Painter, c: Pos2, col: Color32) {
    let mut pts = Vec::new();
    for k in 0..=12 { let u = k as f32 / 12.; pts.push(pos2(c.x - 7. + 14. * u, c.y - 3.6 * (std::f32::consts::PI * u).sin())); }
    for k in (0..=12).rev() { let u = k as f32 / 12.; pts.push(pos2(c.x - 7. + 14. * u, c.y + 3.6 * (std::f32::consts::PI * u).sin())); }
    p.add(Shape::closed_line(pts, Stroke::new(1.3_f32, col)));
    p.circle_filled(c, 1.8, col);
}

// ---- inspector ---------------------------------------------------------------

impl Editor {
    pub(crate) fn v(&self, k: &'static str, d: f32) -> f32 { *self.vals.get(k).unwrap_or(&d) }

    /// Why the current tab has nothing to edit, if it doesn't.
    fn inspector_hint(&self, tab: usize) -> Option<&'static str> {
        use crate::edit::Kind;
        let Some(kind) = self.selected_kind() else { return Some("Select a clip on the timeline\nto edit its properties") };
        match (tab, kind) {
            (0..=2, Kind::Audio) => Some("Audio clips have no picture.\nOpen the Sound tab to edit them."),
            (3, Kind::Image | Kind::Text) => Some("This clip has no sound."),
            (4, k) if k != Kind::Text => Some("Select a title clip to edit its text.\nAdd one with Title in the Library."),
            _ => None,
        }
    }

    pub fn inspector(&mut self, ui: &mut egui::Ui, paint: &egui::Painter, ins_r: Rect) {
        card(paint, ins_r);
        let ctx = ui.ctx().clone();
        let tab = self.tab;
        if let Some(msg) = self.inspector_hint(tab) {
            self.editing = None;
            let lines: Vec<&str> = msg.lines().collect();
            for (i, l) in lines.iter().enumerate() {
                paint.text(ins_r.center() + vec2(0., (i as f32 - (lines.len() as f32 - 1.) / 2.) * 18.), Align2::CENTER_CENTER, *l, sans(12.5), dim());
            }
            return;
        }
        let hovered = ctx.input(|i| i.pointer.hover_pos()).map_or(false, |p| ins_r.contains(p)) && self.popup.is_none();
        if hovered { self.scroll[tab] += ctx.input(|i| i.smooth_scroll_delta.y); }
        let max = (self.content_h - ins_r.height() + 12.).max(0.);
        self.scroll[tab] = self.scroll[tab].clamp(-max, 0.);

        let inner = ins_r.shrink(1.);
        let mut c = Cur { p: paint.with_clip_rect(inner), area: inner, y: ins_r.top() + 8. + self.scroll[tab], x0: ins_r.left(), w: ins_r.width() };
        match tab {
            0 => self.tab_transform(ui, &mut c),
            1 => self.tab_color(ui, &mut c),
            2 => self.tab_effects(ui, &mut c),
            3 => self.tab_sound(ui, &mut c),
            _ => self.tab_text(ui, &mut c),
        }
        self.content_h = c.y - (ins_r.top() + self.scroll[tab]);

        if max > 0. {
            let vis = ins_r.height() - 12.;
            let th = (vis * vis / self.content_h).clamp(24., vis);
            let ty = ins_r.top() + 6. + (vis - th) * (-self.scroll[tab] / max);
            paint.rect_filled(Rect::from_min_size(pos2(ins_r.right() - 6., ty), vec2(3., th)), 1.5, white(46));
        }
        self.popup_ui(ui, paint);
    }

    // ---- values --------------------------------------------------------------------------

    /// Normalised value of `p` as the user sees it: on an animated property that is the
    /// interpolated value under the playhead.
    pub(crate) fn shown(&self, p: &P, kf: Option<&'static str>) -> f32 {
        if let Some(k) = kf {
            if let Some(keys) = self.keys.get(k).filter(|v| !v.is_empty()) {
                let mut sorted = keys.clone();
                sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
                return graph::sample(&sorted, *self.preset_of.get(k).unwrap_or(&0), self.head);
            }
        }
        self.v(p.key, p.dn())
    }

    /// Stores a new value. On an animated property this edits the key under the playhead, or
    /// adds one there, so the picture follows what the control shows.
    pub(crate) fn commit(&mut self, p: &P, kf: Option<&'static str>, n: f32) {
        let n = n.clamp(0., 1.);
        self.vals.insert(p.key, n);
        if let Some(k) = kf {
            let head = self.head;
            if let Some(keys) = self.keys.get_mut(k).filter(|v| !v.is_empty()) {
                match keys.iter().position(|t| (t.0 - head).abs() < 1. / 60.) { Some(i) => keys[i].1 = n, None => keys.push((head, n)) }
                self.graph_sel = k;
            }
        }
        self.shown = None;
    }

    /// Value box that becomes a text field when clicked. Returns the typed text once confirmed
    /// (Enter, or clicking elsewhere); Esc cancels.
    pub(crate) fn num_field(&mut self, ui: &mut egui::Ui, c: &Cur, id: Id, r: Rect, cap: &str, shown: &str, start: &str) -> Option<String> {
        self.num_field_scrub(ui, c, id, r, cap, shown, start, None)
    }

    /// `scrub` = (current real value, lowest, highest): dragging sideways over the box then changes
    /// the value (the whole range in about 300 px, ten times finer with Shift) and returns it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn num_field_scrub(&mut self, ui: &mut egui::Ui, c: &Cur, id: Id, r: Rect, cap: &str, shown: &str, start: &str, scrub: Option<(f32, f32, f32)>) -> Option<String> {
        let editing = self.editing.as_ref().is_some_and(|e| e.0 == id);
        if !editing {
            if cap.is_empty() { field(&c.p, r, shown); } else { field2(&c.p, r, cap, shown); }
            let sense = if scrub.is_some() { Sense::click_and_drag() } else { Sense::click() };
            if let Some(res) = hit_in(ui, c, id, r, sense) {
                if res.hovered() || res.dragged() {
                    c.p.rect_stroke(r, 6., Stroke::new(1.0_f32, white(100)), StrokeKind::Inside);
                    if scrub.is_some() { ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal); }
                }
                if res.clicked() { self.editing = Some((id, start.to_owned(), true)); ui.ctx().request_repaint(); }
                if let (true, Some((v, lo, hi))) = (res.dragged(), scrub) {
                    let fine = if ui.input(|i| i.modifiers.shift) { 0.1 } else { 1.0 };
                    let dx = res.drag_delta().x;
                    if dx != 0. { return Some(format!("{}", (v + dx * (hi - lo) / 300. * fine).clamp(lo, hi))); }
                }
            }
            return None;
        }
        let (mut out, mut finished) = (None, false);
        if let Some((_, text, first)) = self.editing.as_mut() {
            c.p.rect_filled(r, 6., rgba(0, 0, 0, 130));
            c.p.rect_stroke(r, 6., Stroke::new(1.3_f32, ACCENT), StrokeKind::Inside);
            let er = if cap.is_empty() { r.shrink2(vec2(4., 1.)) } else {
                c.p.text(r.left_center() + vec2(9., 0.), Align2::LEFT_CENTER, cap, sans(11.), dim());
                Rect::from_min_max(pos2(r.left() + 30., r.top() + 1.), pos2(r.right() - 4., r.bottom() - 1.))
            };
            let edit = egui::TextEdit::singleline(text).id(id).frame(egui::Frame::NONE).font(sans(12.)).text_color(INK)
                .horizontal_align(egui::Align::Center).vertical_align(egui::Align::Center).desired_width(er.width());
            let res = ui.put(er, edit);
            if *first {
                *first = false;
                res.request_focus();
                if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), id) {
                    st.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(text.chars().count()))));
                    st.store(ui.ctx(), id);
                }
            } else if res.lost_focus() {
                finished = true;
                if !ui.input(|i| i.key_pressed(egui::Key::Escape)) { out = Some(text.clone()); }
            }
        }
        if finished { self.editing = None; }
        out
    }

    /// Value box for a real-unit control `p` (optionally captioned). Returns the new real value.
    pub(crate) fn pfield(&mut self, ui: &mut egui::Ui, c: &Cur, p: &P, real: f32, r: Rect, cap: &str) -> Option<f32> {
        let start = format!("{:.*}", p.dec, real);
        let s = self.num_field_scrub(ui, c, Id::new(("num", p.key)), r, cap, &p.show(real), &start, Some((real, p.lo, p.hi)))?;
        let t = s.trim().to_ascii_lowercase();
        if p.key == ins::PAN.key {
            // "L 30" / "R 30" / "centre" are what the box shows, so they are accepted too
            let side = |pre: &str| t.strip_prefix(pre).and_then(|rest| parse_num(rest.trim()));
            if t.starts_with("c") { return Some(0.); }
            if let Some(v) = side("l") { return Some((-v.abs()).clamp(p.lo, p.hi)); }
            if let Some(v) = side("r") { return Some(v.abs().clamp(p.lo, p.hi)); }
        }
        parse_num(&s).map(|v| v.clamp(p.lo, p.hi))
    }

    // ---- reusable rows ---------------------------------------------------------------------

    /// Collapsible section header. ctl: 0 none, 2 auto button, 3 reset wheels, 4 reset HSL,
    /// 5 reset curves, 6 reset levels, 7 reset effects, 8 reset equalizer.
    pub(crate) fn section(&mut self, ui: &mut egui::Ui, c: &mut Cur, idx: usize, name: &str, ctl: u8) -> bool {
        let r = c.row(30.);
        if c.seen(r) {
            let hit_r = Rect::from_min_max(r.min, pos2(r.right() - 80., r.bottom()));
            if let Some(res) = hit_in(ui, &*c, Id::new(("sec", idx)), hit_r, Sense::click()) {
                if res.clicked() { self.open[idx] = !self.open[idx]; }
            }
            chev(&c.p, c.at(22., 15.), self.open[idx], INK);
            c.p.text(c.at(40., 15.), Align2::LEFT_CENTER, name, sans(13.), INK);
            match ctl {
                2 => {
                    let br = Rect::from_center_size(c.at(c.w - 40., 15.), vec2(50., 22.));
                    auto_btn(&c.p, br.center());
                    if let Some(res) = hit_in(ui, &*c, Id::new(("auto", idx)), br, Sense::click()) {
                        if res.clicked() { self.auto_pending = if idx == 3 { 1 } else { 2 }; }
                    }
                }
                3..=8 => {
                    let br = Rect::from_center_size(c.at(c.w - 40., 15.), vec2(56., 22.));
                    let mut col = dim();
                    if let Some(res) = hit_in(ui, &*c, Id::new(("reset", ctl)), br, Sense::click()) {
                        if res.hovered() { col = INK; }
                        if res.clicked() { self.reset_group(ctl); }
                    }
                    c.p.text(br.center(), Align2::CENTER_CENTER, if ctl == 7 { "Clear" } else { "Reset" }, sans(12.), col);
                }
                _ => {}
            }
        }
        c.y += 30.;
        self.open[idx]
    }

    /// Puts a group of controls back to their defaults.
    fn reset_group(&mut self, ctl: u8) {
        let mut keys: Vec<&'static str> = Vec::new();
        match ctl {
            3 => for w in &ins::WHEELS { keys.extend([w.x, w.y, w.luma.key]); },
            4 => keys.extend(ins::HSL_KEYS.iter().flatten()),
            5 => keys.extend(ins::CURVE_KEYS.iter().flatten()),
            6 => keys.extend(ins::LEVELS.iter().map(|p| p.key)),
            7 => for i in 0..ins::FX.len() {
                let fx = &ins::FX[i];
                keys.extend([fx.on, fx.off]);
                if let Some((m, _)) = fx.mode { keys.push(m); }
                keys.extend(fx.params.iter().map(|p| p.key));
            },
            8 => keys.extend(ins::EQ.iter().map(|(p, _)| p.key)),
            _ => {}
        }
        for k in keys { self.vals.remove(k); }
        self.shown = None;
    }

    /// Centre link button: when on, it ties values together.
    pub(crate) fn link_btn(&mut self, ui: &mut egui::Ui, c: &Cur, key: &'static str, ctr: Pos2) {
        let on = self.v(key, 0.) > 0.5;
        let r = Rect::from_center_size(ctr, vec2(34., 34.));
        if let Some(res) = hit_in(ui, c, Id::new(("link", key)), r, Sense::click()) {
            if res.clicked() { self.vals.insert(key, if on { 0. } else { 1. }); }
        }
        c.p.rect_filled(r, 9., if on { rgba(74, 125, 230, 190) } else { white(14) });
        c.p.rect_stroke(r, 9., Stroke::new(1.0_f32, white(if on { 70 } else { 36 })), StrokeKind::Inside);
        link_icon(&c.p, ctr, if on { Color32::WHITE } else { dim() }, on);
    }

    /// Per-property keyframe control: previous, add/remove at playhead, next.
    pub(crate) fn kf(&mut self, ui: &mut egui::Ui, c: &Cur, key: &'static str, pos: Pos2) {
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
            let st = Stroke::new(1.5_f32, col);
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

    /// Label + slider + editable value box (+ optional keyframe diamond).
    pub(crate) fn srow(&mut self, ui: &mut egui::Ui, c: &mut Cur, p: &P, track: Option<&[Color32]>, kf: Option<&'static str>) {
        let h = 36.;
        if c.seen(c.row(h)) {
            let ry = c.y + h / 2.;
            let lw = if kf.is_some() { 80. } else { 92. };
            // label: click shows the keyframe curve, double-click resets the value
            if let Some(res) = hit_in(ui, &*c, Id::new(("lab", p.key)), Rect::from_min_size(c.at(12., 4.), vec2(lw, h - 8.)), Sense::click()) {
                if res.double_clicked() { self.commit(p, kf, p.dn()); }
                else if res.clicked() { if let Some(k) = kf { self.graph_sel = k; ui.ctx().request_repaint(); } }
            }
            let active_kf = kf.is_some_and(|k| self.graph_sel == k);
            if active_kf { c.p.rect_filled(Rect::from_min_size(c.at(10., 6.), vec2(3., h - 12.)), 1.5, ACCENT); }
            c.p.text(pos2(c.x0 + 20., ry), Align2::LEFT_CENTER, p.label, sans(12.), if active_kf { INK } else { dim() });
            let (s0, s1, vx) = if kf.is_some() { (96., 180., c.w - 86.) } else { (106., 220., c.w - 44.) };
            let sr = Rect::from_min_size(pos2(c.x0 + s0, ry - 0.5), vec2(s1 - s0, 1.));
            let mut n = self.shown(p, kf);
            let before = n;
            let origin = if p.lo < 0. && p.hi > 0. { -p.lo / (p.hi - p.lo) } else { 0. };
            slider2(ui, &c.p, p.key, sr, &mut n, origin, track, c.area);
            if (n - before).abs() > 1e-6 { self.commit(p, kf, n); }
            let real = p.real(self.shown(p, kf));
            if let Some(v) = self.pfield(ui, &*c, p, real, Rect::from_center_size(pos2(c.x0 + vx, ry), vec2(56., 24.)), "") { self.commit(p, kf, p.norm(v)); }
            if let Some(k) = kf { let pos = pos2(c.x0 + c.w - 28., ry); self.kf(ui, &*c, k, pos); }
        }
        c.y += h;
    }

    /// Label + wide value box + keyframe diamond (no slider).
    fn frow(&mut self, ui: &mut egui::Ui, c: &mut Cur, p: &P, kf: &'static str) {
        let h = 36.;
        if c.seen(c.row(h)) {
            if let Some(res) = hit_in(ui, &*c, Id::new(("lab", p.key)), Rect::from_min_size(c.at(12., 4.), vec2(100., h - 8.)), Sense::click()) {
                if res.double_clicked() { self.commit(p, Some(kf), p.dn()); }
                else if res.clicked() { self.graph_sel = kf; ui.ctx().request_repaint(); }
            }
            let active = self.graph_sel == kf;
            if active { c.p.rect_filled(Rect::from_min_size(c.at(10., 6.), vec2(3., h - 12.)), 1.5, ACCENT); }
            c.p.text(c.at(20., h / 2.), Align2::LEFT_CENTER, p.label, sans(12.), if active { INK } else { dim() });
            let real = p.real(self.shown(p, Some(kf)));
            if let Some(v) = self.pfield(ui, &*c, p, real, Rect::from_center_size(c.at(c.w - 96., h / 2.), vec2(86., 24.)), "") { self.commit(p, Some(kf), p.norm(v)); }
            let pos = c.at(c.w - 28., h / 2.);
            self.kf(ui, &*c, kf, pos);
        }
        c.y += h;
    }

    pub(crate) fn toggle_row(&mut self, ui: &mut egui::Ui, c: &mut Cur, key: &'static str, label: &str, def: bool) {
        let h = 34.;
        if c.seen(c.row(h)) {
            c.p.text(c.at(20., h / 2.), Align2::LEFT_CENTER, label, sans(12.), INK);
            let on = self.v(key, if def { 1. } else { 0. }) > 0.5;
            let r = Rect::from_center_size(c.at(c.w - 40., h / 2.), vec2(36., 20.));
            if let Some(res) = hit_in(ui, &*c, Id::new(("tg", key)), r, Sense::click()) {
                if res.clicked() { self.vals.insert(key, if on { 0. } else { 1. }); self.shown = None; }
            }
            c.p.rect_filled(r, 10., if on { rgba(74, 125, 230, 210) } else { white(26) });
            c.p.rect_stroke(r, 10., Stroke::new(1.0_f32, white(40)), StrokeKind::Inside);
            let kx = if on { r.right() - 10. } else { r.left() + 10. };
            c.p.circle_filled(pos2(kx, r.center().y), 7., Color32::WHITE);
        }
        c.y += h;
    }

    pub(crate) fn chips(&mut self, ui: &mut egui::Ui, c: &mut Cur, key: &'static str, items: &[&str], w: f32) {
        let h = 34.;
        if c.seen(c.row(h)) {
            let cur = self.v(key, 0.) as usize;
            for (i, name) in items.iter().enumerate() {
                let r = Rect::from_min_size(c.at(16. + (w + 6.) * i as f32, 5.), vec2(w, 24.));
                if let Some(res) = hit_in(ui, &*c, Id::new((key, i)), r, Sense::click()) {
                    if res.clicked() { self.vals.insert(key, i as f32); self.shown = None; }
                }
                let on = i == cur;
                c.p.rect_filled(r, 12., if on { rgba(74, 125, 230, 170) } else { white(14) });
                c.p.rect_stroke(r, 12., Stroke::new(1.0_f32, white(if on { 70 } else { 30 })), StrokeKind::Inside);
                c.p.text(r.center(), Align2::CENTER_CENTER, name, sans(11.5), if on { Color32::WHITE } else { dim() });
            }
        }
        c.y += h;
    }

    /// Dropdown button; clicking it opens a list that writes the picked index into `key`.
    pub(crate) fn dropdown_row(&mut self, ui: &mut egui::Ui, c: &mut Cur, key: &'static str, label: &str, items: Vec<String>) {
        let h = 38.;
        if c.seen(c.row(h)) {
            c.p.text(c.at(20., h / 2.), Align2::LEFT_CENTER, label, sans(12.), dim());
            let cur = (self.v(key, 0.) as usize).min(items.len().saturating_sub(1));
            let r = Rect::from_min_size(c.at(106., 7.), vec2(c.w - 122., 24.));
            dropdown(&c.p, r, items.get(cur).map_or("", |s| s.as_str()));
            if let Some(res) = hit_in(ui, &*c, Id::new(("dd", key)), r, Sense::click()) {
                if res.clicked() { self.popup = Some(Popup { target: PopupFor::Value(key), anchor: r, items, current: cur, fresh: true }); }
            }
        }
        c.y += h;
    }

    /// The open dropdown list, drawn over everything.
    fn popup_ui(&mut self, ui: &mut egui::Ui, paint: &egui::Painter) {
        let Some(mut pop) = self.popup.take() else { return };
        let (rh, w) = (26., pop.anchor.width().max(130.));
        let h = pop.items.len() as f32 * rh + 8.;
        let screen = ui.max_rect();
        let below = pop.anchor.bottom() + 4.;
        let top = if below + h <= screen.bottom() - 8. { below } else { (pop.anchor.top() - 4. - h).max(screen.top() + 8.) };
        let r = Rect::from_min_size(pos2(pop.anchor.left().min(screen.right() - w - 8.), top), vec2(w, h));
        paint.rect_filled(r, 10., rgba(32, 36, 42, 250));
        paint.rect_stroke(r, 10., Stroke::new(1.0_f32, white(50)), StrokeKind::Inside);
        let mut picked = None;
        for (i, name) in pop.items.iter().enumerate() {
            let row = Rect::from_min_size(r.min + vec2(4., 4. + i as f32 * rh), vec2(w - 8., rh));
            let res = ui.interact(row, Id::new(("popup", i)), Sense::click());
            if res.hovered() { paint.rect_filled(row, 6., white(26)); ui.ctx().set_cursor_icon(CursorIcon::PointingHand); }
            paint.text(row.left_center() + vec2(10., 0.), Align2::LEFT_CENTER, name, sans(12.), if i == pop.current { BLUE_ACCENT } else { INK });
            if res.clicked() { picked = Some(i); }
        }
        let outside = !pop.fresh && ui.input(|i| i.pointer.any_click()) && !ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| r.contains(p));
        pop.fresh = false;
        if let Some(i) = picked {
            match pop.target {
                PopupFor::Value(k) => { self.vals.insert(k, i as f32); }
                PopupFor::Font => self.set_font(i),
            }
            self.shown = None;
        } else if !outside && !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.popup = Some(pop);
        }
    }

    // ---- tab 0: Transform ----

    fn tab_transform(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if self.section(ui, c, 0, "Transform", 0) {
            self.frow(ui, c, &ins::POS_X, "kf.x");
            self.frow(ui, c, &ins::POS_Y, "kf.y");
            self.srow(ui, c, &ins::SCALE, None, Some("kf.scale"));
            self.srow(ui, c, &ins::ROTATION, None, Some("kf.rot"));
            self.srow(ui, c, &ins::OPACITY, None, Some("kf.op"));
            c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
            c.y += 8.;
        }
        if self.section(ui, c, 1, "Crop", 0) {
            let h = 124.;
            if c.seen(c.row(h)) {
                let (cx, cy) = (c.x0 + c.w / 2., c.y + h / 2.);
                let linked = self.v("link.crop", 0.) > 0.5;
                if linked {
                    let st = Stroke::new(1.2_f32, rgba(74, 125, 230, 180));
                    c.p.line_segment([pos2(cx, cy - 34.), pos2(cx, cy + 34.)], st);
                    c.p.line_segment([pos2(cx - 53., cy), pos2(cx + 53., cy)], st);
                }
                let mut set = None;
                // (index into CROP, offset, caption)
                for (i, dx, dy, cap) in [(2usize, 0., -46., "Top"), (0, -92., 0., "Left"), (1, 92., 0., "Right"), (3, 0., 46., "Bottom")] {
                    let p = &ins::CROP[i];
                    let real = p.real(self.v(p.key, p.dn()));
                    if let Some(v) = self.pfield(ui, &*c, p, real, Rect::from_center_size(pos2(cx + dx, cy + dy), vec2(78., 24.)), cap) { set = Some((i, v)); }
                }
                if let Some((i, v)) = set {
                    for j in if linked { 0..4 } else { i..i + 1 } { let q = &ins::CROP[j]; self.commit(q, None, q.norm(v)); }
                }
                self.link_btn(ui, &*c, "link.crop", pos2(cx, cy));
            }
            c.y += h + 6.;
        }
        if self.section(ui, c, 2, "Distort", 0) {
            // vertical corner pins; the centre link ties opposite corners together
            let h = 130.;
            if c.seen(c.row(h)) {
                let (cx, cy) = (c.x0 + c.w / 2., c.y + h / 2.);
                let linked = self.v("link.dist", 0.) > 0.5;
                if linked {
                    let st = Stroke::new(1.2_f32, rgba(74, 125, 230, 180));
                    c.p.line_segment([pos2(cx - 64., cy - 46.), pos2(cx + 64., cy + 46.)], st);
                    c.p.line_segment([pos2(cx + 64., cy - 46.), pos2(cx - 64., cy + 46.)], st);
                }
                let mut set = None;
                for (i, dx, dy, cap) in [(0usize, -100., -46., "TL"), (1, 100., -46., "TR"), (2, -100., 46., "BL"), (3, 100., 46., "BR")] {
                    let p = &ins::DISTORT[i];
                    let real = p.real(self.v(p.key, p.dn()));
                    if let Some(v) = self.pfield(ui, &*c, p, real, Rect::from_center_size(pos2(cx + dx, cy + dy), vec2(78., 24.)), cap) { set = Some((i, v)); }
                }
                if let Some((i, v)) = set {
                    let opposite = [3usize, 2, 1, 0][i];
                    for j in if linked { vec![i, opposite] } else { vec![i] } { let q = &ins::DISTORT[j]; self.commit(q, None, q.norm(v)); }
                }
                self.link_btn(ui, &*c, "link.dist", pos2(cx, cy));
            }
            c.y += h + 6.;
        }
        c.y += 10.;
    }

    // ---- tab 1: Color ----

    fn tab_color(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        self.color_basic(ui, c);
        for step in 0..3 {
            c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
            c.y += 8.;
            match step { 0 => self.color_wheels(ui, c), 1 => self.color_hsl(ui, c), _ => self.color_curves(ui, c) }
        }
        c.y += 10.;
    }

    fn color_basic(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if self.section(ui, c, 3, "Light", 2) {
            for p in &ins::LIGHT { self.srow(ui, c, p, None, None); }
        }
        if self.section(ui, c, 4, "Color", 2) {
            let warm = [hsv(0.6, 0.7, 0.95), hsv(0.12, 0.8, 0.98)];
            let tint = [hsv(0.33, 0.7, 0.85), hsv(0.85, 0.7, 0.9)];
            self.srow(ui, c, &ins::COLOR[0], Some(&warm[..]), None);
            self.srow(ui, c, &ins::COLOR[1], Some(&tint[..]), None);
            self.srow(ui, c, &ins::COLOR[2], None, None);
            self.srow(ui, c, &ins::COLOR[3], None, None);
        }
        if self.section(ui, c, 5, "Look", 0) {
            self.dropdown_row(ui, c, ins::FILTER_KEY, "Filter", ins::FILTERS.iter().map(|f| f.1.to_owned()).collect());
            self.srow(ui, c, &ins::FILTER_INTENSITY, None, None);
        }
    }

    fn color_wheels(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if !self.section(ui, c, 6, "Color Wheels", 3) { return; }
        let (cw, ch, rad) = ((c.w - 28.) / 2., 200., 52.);
        for (i, w) in ins::WHEELS.iter().enumerate() {
            let (col, row) = ((i % 2) as f32, (i / 2) as f32);
            let (x0, y0) = (c.x0 + 14. + col * cw, c.y + row * ch);
            let ctr = pos2(x0 + cw / 2., y0 + 24. + rad);
            if !c.seen(Rect::from_min_size(pos2(x0, y0), vec2(cw, ch))) { continue; }
            c.p.text(pos2(x0 + cw / 2., y0 + 10.), Align2::CENTER_CENTER, w.name, sans(12.), INK);
            if let Some(res) = hit_in(ui, &*c, Id::new(("wheel", i)), Rect::from_center_size(ctr, vec2(rad * 2., rad * 2.)), Sense::click_and_drag()) {
                if res.double_clicked() { self.vals.insert(w.x, 0.); self.vals.insert(w.y, 0.); self.shown = None; }
                else if res.dragged() || res.clicked() {
                    if let Some(pt) = res.interact_pointer_pos() {
                        let mut d = (pt - ctr) / (rad * 0.82);
                        if d.length() > 1. { d = d / d.length(); }
                        self.vals.insert(w.x, d.x);
                        self.vals.insert(w.y, d.y);
                        self.shown = None;
                    }
                }
            }
            let (tx, ty) = (self.v(w.x, 0.), self.v(w.y, 0.));
            let h = vec2(ease(ui.ctx(), Id::new(("ease.w", w.x)), tx), ease(ui.ctx(), Id::new(("ease.w", w.y)), ty));
            grade_wheel(&c.p, ctr, rad, h);

            // hue and amount of the picked colour, both typeable
            let amount = vec2(tx, ty).length().min(1.) * 100.;
            let deg = if amount < 0.5 { 0. } else { wheel_hue(vec2(tx, ty)) * 360. };
            let fw = (cw - 8. - 6.) / 2.;
            let fy = y0 + 24. + rad * 2. + 14.;
            let hue_p = P::new("wheel.h", "H", 0., 360., 0., 0, "\u{00B0}");
            let amt_p = P::new("wheel.a", "A", 0., 100., 0., 0, "");
            let mut set: Option<(f32, f32)> = None;
            let hid = Id::new(("whue", i));
            let aid = Id::new(("wamt", i));
            if let Some(s) = self.num_field(ui, &*c, hid, Rect::from_min_size(pos2(x0 + 4., fy), vec2(fw, 22.)), "H", &hue_p.show(deg.round()), &format!("{:.0}", deg)) {
                if let Some(v) = parse_num(&s) { set = Some((v.rem_euclid(360.), amount.max(25.))); }
            }
            if let Some(s) = self.num_field(ui, &*c, aid, Rect::from_min_size(pos2(x0 + 4. + fw + 6., fy), vec2(fw, 22.)), "A", &amt_p.show(amount.round()), &format!("{:.0}", amount)) {
                if let Some(v) = parse_num(&s) { set = Some((if amount < 0.5 { 0. } else { deg }, v.clamp(0., 100.))); }
            }
            if let Some((hue, amt)) = set {
                let a = (hue - 100.).to_radians();
                let len = amt / 100.;
                self.vals.insert(w.x, a.cos() * len);
                self.vals.insert(w.y, a.sin() * len);
                self.shown = None;
            }

            // luma of this wheel's tonal range
            let ly = y0 + 24. + rad * 2. + 48.;
            let sr = Rect::from_min_size(pos2(x0 + 10., ly + 11.), vec2(cw - 20. - 50., 1.));
            let mut n = self.v(w.luma.key, w.luma.dn());
            let before = n;
            let shade = [Color32::from_gray(8), Color32::from_gray(118), Color32::from_gray(236)];
            slider2(ui, &c.p, w.luma.key, sr, &mut n, 0.5, Some(&shade[..]), c.area);
            if (n - before).abs() > 1e-6 { self.commit(&w.luma, None, n); }
            let real = w.luma.real(self.v(w.luma.key, w.luma.dn()));
            if let Some(v) = self.pfield(ui, &*c, &w.luma, real, Rect::from_min_size(pos2(x0 + cw - 4. - 42., ly), vec2(42., 22.)), "") { self.commit(&w.luma, None, w.luma.norm(v)); }
        }
        c.y += ch * 2.;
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
                if i == sel { c.p.circle_stroke(ctr, 13., Stroke::new(2.0_f32, Color32::WHITE)); }
            }
        }
        c.y += h;

        let rainbow: Vec<Color32> = (0..=12).map(|i| hsv(i as f32 / 12., 0.75, 0.95)).collect();
        let hue = if sel == 0 { 0. } else { HSL_BANDS[sel - 1].0 };
        let hue_track = if sel == 0 { rainbow } else { (0..=4).map(|i| hsv(hue + (i as f32 - 2.) * 0.06, 0.75, 0.95)).collect() };
        let sat = [Color32::from_gray(100), hsv(hue, 0.75, 0.95)];
        let lum = [Color32::BLACK, Color32::from_gray(128), Color32::WHITE];
        self.hsl_row(ui, c, &ins::hsl_p(sel, 0), &hue_track);
        self.hsl_row(ui, c, &ins::hsl_p(sel, 1), &sat);
        self.hsl_row(ui, c, &ins::hsl_p(sel, 2), &lum);
    }

    /// Label and value on top, full-width gradient slider underneath.
    fn hsl_row(&mut self, ui: &mut egui::Ui, c: &mut Cur, p: &P, track: &[Color32]) {
        let h = 60.;
        if c.seen(c.row(h)) {
            if let Some(res) = hit_in(ui, &*c, Id::new(("lab", p.key)), Rect::from_min_size(c.at(12., 4.), vec2(110., 24.)), Sense::click()) {
                if res.double_clicked() { self.commit(p, None, p.dn()); }
            }
            c.p.text(c.at(18., 16.), Align2::LEFT_CENTER, p.label, sans(13.), INK);
            let mut n = self.v(p.key, p.dn());
            let before = n;
            let sr = Rect::from_min_size(c.at(18., 43.), vec2(c.w - 36., 1.));
            slider2(ui, &c.p, p.key, sr, &mut n, 0.5, Some(track), c.area);
            if (n - before).abs() > 1e-6 { self.commit(p, None, n); }
            let real = p.real(self.v(p.key, p.dn()));
            if let Some(v) = self.pfield(ui, &*c, p, real, Rect::from_min_size(c.at(c.w - 74., 4.), vec2(58., 24.)), "") { self.commit(p, None, p.norm(v)); }
        }
        c.y += h;
    }

    fn color_curves(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if self.section(ui, c, 8, "Curves", 5) {
            self.chips(ui, c, "cv.ch", &["RGB", "Red", "Green", "Blue"], 62.);
            let (bw, bh) = (c.w - 32., 176.);
            let b = Rect::from_min_size(c.at(16., 4.), vec2(bw, bh));
            if c.seen(b) { self.curve_box(ui, c, b); }
            c.y += bh + 14.;
        }
        if self.section(ui, c, 9, "Levels", 6) {
            for p in &ins::LEVELS { self.srow(ui, c, p, None, None); }
        }
    }

    /// The curve editor: click empty space to add a point, drag a point to move it,
    /// double-click or right-click a point to remove it.
    fn curve_box(&mut self, ui: &mut egui::Ui, c: &Cur, b: Rect) {
        let ch = (self.v("cv.ch", 0.) as usize).min(3);
        let inner = b.shrink(10.);
        let to_screen = |x: f32, y: f32| pos2(inner.left() + x * inner.width(), inner.bottom() - y * inner.height());
        let mut pts = ins::curve_points(&|k, d| self.v_dyn(k, d), ch);
        let drag_id = Id::new("curve.drag");
        let mut changed = false;
        if let Some(res) = hit_in(ui, c, Id::new("curvebox"), b, Sense::click_and_drag()) {
            let nearest = |pos: Pos2, pts: &[(f32, f32)]| pts.iter().enumerate()
                .map(|(i, &(x, y))| (i, to_screen(x, y).distance(pos))).filter(|(_, d)| *d < 12.)
                .min_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i);
            let pos_to_xy = |pos: Pos2| (((pos.x - inner.left()) / inner.width()).clamp(0., 1.), ((inner.bottom() - pos.y) / inner.height()).clamp(0., 1.));
            if res.drag_started() {
                let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(b.center());
                let mut hit = nearest(origin, &pts);
                if hit.is_none() && pts.len() < ins::CURVE_MAX {
                    let (x, y) = pos_to_xy(origin);
                    pts.push((x, y));
                    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
                    hit = pts.iter().position(|p| (p.0 - x).abs() < 1e-6 && (p.1 - y).abs() < 1e-6);
                    changed = true;
                }
                ui.ctx().data_mut(|d| d.insert_temp(drag_id, hit.map_or(-1_i32, |i| i as i32)));
            }
            if res.dragged() {
                let idx = ui.ctx().data(|d| d.get_temp::<i32>(drag_id)).unwrap_or(-1);
                if let (true, Some(pos)) = (idx >= 0, res.interact_pointer_pos()) {
                    let i = idx as usize;
                    let (x, y) = pos_to_xy(pos);
                    if i < pts.len() {
                        let last = pts.len() - 1;
                        let x = if i == 0 { 0. } else if i == last { 1. } else { x.clamp(pts[i - 1].0 + 0.01, pts[i + 1].0 - 0.01) };
                        pts[i] = (x, y);
                        changed = true;
                    }
                }
            }
            let remove = |pos: Option<Pos2>, pts: &mut Vec<(f32, f32)>| -> bool {
                match pos.and_then(|p| nearest(p, pts)) {
                    Some(i) if i != 0 && i != pts.len() - 1 => { pts.remove(i); true }
                    _ => false,
                }
            };
            if res.double_clicked() || res.secondary_clicked() { changed |= remove(res.interact_pointer_pos(), &mut pts); }
        }
        if changed { ins::set_curve(&mut self.vals, ch, &pts); self.shown = None; }

        // drawing
        let p = &c.p;
        p.rect_filled(b, 8., rgba(0, 0, 0, 60));
        p.rect_stroke(b, 8., Stroke::new(1.0_f32, white(30)), StrokeKind::Inside);
        for k in 1..4 {
            let f = k as f32 / 4.;
            p.line_segment([pos2(inner.left() + inner.width() * f, inner.top()), pos2(inner.left() + inner.width() * f, inner.bottom())], Stroke::new(1.0_f32, white(14)));
            p.line_segment([pos2(inner.left(), inner.top() + inner.height() * f), pos2(inner.right(), inner.top() + inner.height() * f)], Stroke::new(1.0_f32, white(14)));
        }
        p.line_segment([inner.left_bottom(), inner.right_top()], Stroke::new(1.0_f32, white(34)));
        let col = match ch { 1 => rgba(255, 90, 90, 255), 2 => rgba(90, 220, 130, 255), 3 => rgba(100, 150, 255, 255), _ => Color32::WHITE };
        let pts = ins::curve_points(&|k, d| self.v_dyn(k, d), ch);
        let f64pts: Vec<(f64, f64)> = pts.iter().map(|&(x, y)| (x as f64, y as f64)).collect();
        let samples = crate::gpu::curve_samples(&f64pts);
        let line: Vec<Pos2> = samples.iter().enumerate().map(|(i, y)| to_screen(i as f32 / 32., *y)).collect();
        p.add(Shape::line(line, Stroke::new(1.8_f32, col)));
        for (x, y) in &pts { p.circle(to_screen(*x, *y), 4.5, col, Stroke::new(1.2_f32, rgba(0, 0, 0, 160))); }
        p.text(b.right_top() + vec2(-10., 12.), Align2::RIGHT_CENTER, "click to add \u{00B7} double-click to remove", sans(9.5), white(60));
    }

    /// `v` for a closure that must not borrow `self` mutably.
    pub(crate) fn v_dyn(&self, k: &str, d: f32) -> f32 { *self.vals.get(k).unwrap_or(&d) }
}
