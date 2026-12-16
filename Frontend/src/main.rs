#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod icons;
mod inspect;
mod panels;
mod fxtab;
mod soundtab;
mod texttab;
mod audio;
mod auto;
mod text;
mod graph;
mod media;
mod edit;
mod compose;
mod gpu;
mod shared_preview;
#[cfg(test)]
mod render_tests;
#[allow(dead_code)]
mod decoder;
use std::collections::HashMap;
use eframe::egui::{self, Align2, Color32, CursorIcon, FontFamily, FontId, Id, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, ViewportCommand, pos2, vec2};

// ---- look (acrylic glass ported from Echo) --------------------------------
const BLUE_ACCENT: Color32 = Color32::from_rgb(120, 160, 255);
const APP_NAME: &str = "Candela";
#[cfg(windows)]
const FROST: (u8, u8, u8, u8) = (0x3A, 0x40, 0x46, 0xA0); // acrylic tint + alpha
const ACCENT: Color32 = Color32::from_rgb(74, 125, 230);
const PLAYHEAD: Color32 = Color32::from_rgb(235, 238, 245);

fn white(a: u8) -> Color32 { Color32::from_white_alpha(a) }
fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 { Color32::from_rgba_unmultiplied(r, g, b, a) }
fn sans(size: f32) -> FontId { FontId::new(size, FontFamily::Proportional) }
fn semibold(size: f32) -> FontId { FontId::new(size, FontFamily::Name("semibold".into())) }
const INK: Color32 = Color32::from_rgb(236, 239, 243);
fn dim() -> Color32 { rgba(236, 239, 243, 150) }

// ---- editor state -------------------------------
struct Editor {
    glass: bool,
    tool: usize,      // 0 select, 1 cut, 2 hand
    tab: usize,       // right-hand toolbar: video, colour, effects, audio, text
    media: usize,     // selected media thumbnail
    playing: bool,
    head: f32,        // playhead, seconds
    open: [bool; 32],  // collapsible inspector sections
    vals: HashMap<&'static str, f32>, // the selected clip's inspector values, normalised 0..1 (see inspect.rs)
    keys: HashMap<&'static str, Vec<(f32, f32)>>, // (time, value) keyframes per property
    graph_sel: &'static str,         // property whose keyframes are shown on the selected clip
    preset_of: HashMap<&'static str, usize>, // easing preset per property
    scroll: [f32; 5],  // inspector scroll per tab
    content_h: f32,
    library: Vec<media::Media>,
    timeline: pluto_timeline_core::Timeline,
    selected: Option<String>, // timeline clip id
    next_id: u32,
    jobs: Option<std::sync::mpsc::Sender<media::Job>>,
    done: Option<std::sync::mpsc::Receiver<media::Done>>,
    preview: Option<egui::TextureHandle>,
    shared: shared_preview::Shared, // zero-copy GL frame (Windows), shown instead of `preview`
    preview_res: u32,  // playback resolution, lines
    preview_fps: u32,
    menu: u8,          // open preview dropdown: 0 none, 1 resolution, 2 fps
    drag_state: Option<edit::DragState>,
    snap: bool,        // snap clip edges to other lanes' edges and the playhead (N)
    pps: f32,          // timeline pixels per second
    shown: Option<(i64, u64)>, // (frame, edit signature) last sent to the renderer
    busy: bool,
    status: String,
    looks: HashMap<String, HashMap<&'static str, f32>>,
    active: Option<String>, // clip whose values are in the inspector
    exporting: Option<std::sync::mpsc::Receiver<edit::ExportMsg>>,
    clip_keys: HashMap<String, edit::KeyData>, // keyframes of clips that are not selected
    pan: f32,  // timeline scroll, seconds
    zoom: f32, // timeline zoom, 1 = whole timeline fits
    editing: Option<(Id, String, bool)>, // value box being typed into: (id, text, first frame)
    popup: Option<panels::Popup>,        // open dropdown list in the inspector
    auto_pending: u8,                    // "Auto" pressed: 1 = Light, 2 = Color; analyses the frame under the playhead
    fx_thumbs: HashMap<&'static str, egui::TextureHandle>, // effect tile pictures
    fx_collapsed: std::collections::HashSet<&'static str>, // effect cards folded in the Effects tab
    search: String,                      // library filter
    lib_scroll: f32,                     // library grid scroll, px
    lane_locked: [bool; 12],             // per lane (TrackId::sort_index): edits blocked
    lane_off: [bool; 12],                // per lane: hidden (video) or muted (audio)
    looks_rev: u64,                      // bumps whenever a stored look or keyframe set changes
    snap_cache: Option<(u64, std::sync::Arc<compose::Snapshot>)>, // last snapshot and the signature it was built for
    fullscreen: bool,                    // preview fills the screen
    audio: audio::Engine,                // preview sound
    fonts_list: Vec<String>,             // fonts available to title clips
}

impl Default for Editor {
    fn default() -> Self {
        Self { glass: false, tool: 0, tab: 0, media: 0, playing: false, head: 0., open: [true; 32], vals: HashMap::new(), keys: HashMap::new(), graph_sel: "", preset_of: HashMap::new(), scroll: [0.; 5], content_h: 0., library: Vec::new(), timeline: Default::default(), selected: None, next_id: 0, jobs: None, done: None, preview: None, shared: Default::default(), preview_res: 720, preview_fps: 30, menu: 0, drag_state: None, snap: true, pps: 40., shown: None, busy: false, status: String::new(), looks: HashMap::new(), active: None, exporting: None, clip_keys: HashMap::new(), pan: 0., zoom: 1.,
               editing: None, popup: None, auto_pending: 0, fx_thumbs: HashMap::new(), fx_collapsed: Default::default(), search: String::new(), lib_scroll: 0.,
               lane_locked: [false; 12], lane_off: [false; 12], looks_rev: 0, snap_cache: None, fullscreen: false, audio: audio::Engine::default(), fonts_list: text::font_names() }
    }
}

// ---- drawing helpers -------------------------------------------------------

/// Rounded rectangle with a vertical colour gradient.
fn grad_rrect(p: &egui::Painter, rect: Rect, rad: f32, top: Color32, bot: Color32) {
    let rad = rad.min(rect.width() / 2.).min(rect.height() / 2.);
    let mut pts: Vec<Pos2> = Vec::new();
    let corners = [
        (rect.right() - rad, rect.top() + rad, 270.),
        (rect.right() - rad, rect.bottom() - rad, 0.),
        (rect.left() + rad, rect.bottom() - rad, 90.),
        (rect.left() + rad, rect.top() + rad, 180.),
    ];
    for (cx, cy, start) in corners {
        for k in 0..=6 {
            let a = (start + 90. * k as f32 / 6.).to_radians();
            pts.push(pos2(cx + rad * a.cos(), cy + rad * a.sin()));
        }
    }
    let colour = |y: f32| top.lerp_to_gamma(bot, ((y - rect.top()) / rect.height().max(1.)).clamp(0., 1.));
    let mut m = egui::Mesh::default();
    m.colored_vertex(rect.center(), colour(rect.center().y));
    for q in &pts { m.colored_vertex(*q, colour(q.y)); }
    let n = pts.len() as u32;
    for i in 0..n { m.add_triangle(0, 1 + i, 1 + (i + 1) % n); }
    p.add(m);
}

/// Frosted card used for every panel.
fn card(p: &egui::Painter, rect: Rect) {
    grad_rrect(p, rect.shrink(0.5), 10., white(24), white(10));
    p.rect_stroke(rect, 10., Stroke::new(1.0_f32, white(30)), StrokeKind::Inside);
}

fn text(p: &egui::Painter, pos: Pos2, al: Align2, s: &str, font: FontId, col: Color32) -> Rect {
    p.text(pos, al, s, font, col)
}

fn diamond(p: &egui::Painter, c: Pos2, col: Color32) {
    let r = 4.5;
    p.add(Shape::closed_line(vec![pos2(c.x, c.y - r), pos2(c.x + r, c.y), pos2(c.x, c.y + r), pos2(c.x - r, c.y)], Stroke::new(1.3_f32, col)));
}

fn star(p: &egui::Painter, c: Pos2, r: f32, col: Color32) {
    let mut m = egui::Mesh::default();
    m.colored_vertex(c, col);
    for i in 0..10 {
        let a = (-90. + 36. * i as f32).to_radians();
        let rr = if i % 2 == 0 { r } else { r * 0.45 };
        m.colored_vertex(pos2(c.x + rr * a.cos(), c.y + rr * a.sin()), col);
    }
    for i in 0..10u32 { m.add_triangle(0, 1 + i, 1 + (i + 1) % 10); }
    p.add(m);
}

fn lock(p: &egui::Painter, c: Pos2, col: Color32, closed: bool) {
    p.rect_filled(Rect::from_center_size(c + vec2(0., 2.), vec2(10., 7.)), 2., col);
    let st = Stroke::new(1.4_f32, col);
    if closed {
        p.circle_stroke(c + vec2(0., -2.), 3., st);
    } else {
        // shackle swung open
        p.line_segment([c + vec2(3., -1.), c + vec2(3., -4.)], st);
        p.circle_stroke(c + vec2(0., -4.), 3., st);
    }
}

/// Small loudspeaker with a sound wave.
fn speaker(p: &egui::Painter, c: Pos2, col: Color32) {
    p.add(Shape::convex_polygon(vec![c + vec2(-7., -2.5), c + vec2(-4., -2.5), c + vec2(0., -6.), c + vec2(0., 6.), c + vec2(-4., 2.5), c + vec2(-7., 2.5)], col, Stroke::NONE));
    let st = Stroke::new(1.3_f32, col);
    for (r, a) in [(3.5_f32, 0.9_f32), (6.5, 0.9)] {
        let pts: Vec<Pos2> = (0..=6).map(|k| { let t = -a + 2. * a * k as f32 / 6.; c + vec2(1. + r * t.cos() * 0.9, r * t.sin()) }).collect();
        p.add(Shape::line(pts, st));
    }
}

type Icon = (&'static [[f32; 2]], &'static [u32], &'static [u32]);

/// Draws a traced PNG icon (normalised 0..1) centred on `c`, `size` px wide, tinted `col`.
fn icon(p: &egui::Painter, ic: &Icon, c: Pos2, size: f32, col: Color32) {
    let o = c - vec2(size / 2., size / 2.);
    let pt = |v: &[f32; 2]| pos2(o.x + v[0] * size, o.y + v[1] * size);
    let mut m = egui::Mesh::default();
    for v in ic.0 { m.colored_vertex(pt(v), col); }
    m.indices = ic.1.to_vec();
    p.add(m);
    // thin outline on every ring = anti-aliased edges
    let mut start = 0usize;
    for &end in ic.2 {
        let end = end as usize;
        p.add(Shape::closed_line(ic.0[start..end].iter().map(pt).collect(), Stroke::new(0.8_f32, col)));
        start = end;
    }
}

fn tool_icon(p: &egui::Painter, i: usize, c: Pos2, col: Color32) {
    match i {
        0 => icon(p, &icons::CURSOR, c, 19., col),
        1 => icon(p, &icons::CUT, c, 21., col),
        _ => icon(p, &icons::HAND, c, 20., col),
    }
}

fn tab_icon(p: &egui::Painter, i: usize, c: Pos2, col: Color32) {
    let v = |x: f32, y: f32| pos2(c.x + x, c.y + y);
    match i {
        0 => icon(p, &icons::FILM, c, 20., col),
        1 => icons::color_wheel(p, c, 24.),
        2 => {
            p.circle_filled(v(-4., 3.), 7., rgba(236, 80, 130, 200));
            p.circle_filled(v(4., 3.), 7., rgba(70, 130, 240, 200));
            p.circle_filled(v(0., -4.), 7., rgba(90, 200, 220, 200));
        }
        3 => icon(p, &icons::WAVE, c, 20., col),
        _ => { text(p, c, Align2::CENTER_CENTER, "T", semibold(20.), col); }
    }
}

// ---- the window -------------------------------------------------------------

impl eframe::App for Editor {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] { [0.; 4] }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let dt = ctx.input(|i| i.stable_dt.min(0.05));
        let area = ui.max_rect();
        let (w, h) = (area.width(), area.height());
        let rc = |x: f32, y: f32, ww: f32, hh: f32| Rect::from_min_size(area.min + vec2(x, y), vec2(ww, hh));
        let paint = ui.painter().clone();
        let hit = |ui: &mut egui::Ui, id: Id, r: Rect| -> Response {
            let res = ui.interact(r, id, Sense::click());
            if res.hovered() { ui.ctx().set_cursor_icon(CursorIcon::PointingHand); }
            res
        };

        // files dropped on the window go to the library
        let dropped: Vec<std::path::PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if !dropped.is_empty() { self.import_paths(dropped); }

        if self.playing {
            self.head = self.audio.advance(self.head, dt);
            if self.head >= self.end_of_clips() { self.head = 0.; self.playing = false; }
            ctx.request_repaint();
        }
        self.shortcuts(&ctx);
        self.sync_look();
        self.update_audio(&ctx);
        let gl = frame.gl().cloned();
        self.pump(&ctx, gl.as_deref());
        while let Some(msg) = self.exporting.as_ref().and_then(|r| r.try_recv().ok()) {
            match msg {
                edit::ExportMsg::Progress(s) => self.status = s,
                edit::ExportMsg::Done(s) => { self.status = s; self.exporting = None; }
            }
        }

        if self.fullscreen { self.fullscreen_ui(ui, &ctx, area); return; }

        // ---- window glass: faint fill over the OS acrylic, sheen, border, top highlight
        let rad = 12.;
        paint.rect_filled(area, rad, rgba(26, 30, 34, if self.glass { 30 } else { 236 }));
        {
            let mut m = egui::Mesh::default();
            let (c0, c1) = (white(26), white(3));
            let y1 = area.top() + 320f32.min(h);
            m.colored_vertex(pos2(area.left(), area.top()), c0);
            m.colored_vertex(pos2(area.right(), area.top()), c0);
            m.colored_vertex(pos2(area.right(), y1), c1);
            m.colored_vertex(pos2(area.left(), y1), c1);
            m.add_triangle(0, 1, 2);
            m.add_triangle(0, 2, 3);
            paint.add(m);
        }
        paint.rect_stroke(area, rad, Stroke::new(1.0_f32, white(55)), StrokeKind::Inside);

        // ---- title bar (40px)
        let drag = ui.interact(rc(0., 0., w, 40.), Id::new("drag"), Sense::click_and_drag());
        if drag.drag_started() { ctx.send_viewport_cmd(ViewportCommand::StartDrag); }
        if drag.double_clicked() {
            let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!max));
        }

        // traffic lights
        for (i, col) in [rgba(255, 95, 87, 255), rgba(254, 188, 46, 255), rgba(40, 200, 64, 255)].into_iter().enumerate() {
            let c = area.min + vec2(18. + 20. * i as f32, 20.);
            let r = hit(ui, Id::new(("light", i)), Rect::from_center_size(c, vec2(18., 18.)));
            paint.circle_filled(c, 6., col);
            if r.clicked() && i == 0 { ctx.send_viewport_cmd(ViewportCommand::Close); }
            if r.clicked() && i == 1 { ctx.send_viewport_cmd(ViewportCommand::Minimized(true)); }
        }
        // app chip
        let chip = rc(92., 6., 92., 28.);
        paint.rect_filled(chip, 8., white(16));
        star(&paint, chip.left_center() + vec2(18., 0.), 7., rgba(120, 160, 255, 255));
        text(&paint, chip.left_center() + vec2(34., 0.), Align2::LEFT_CENTER, APP_NAME, semibold(13.), INK);

        // export (frosted blue, same glass language as the panels)
        let exp = rc(w - 124., 5., 104., 30.);
        let ex = hit(ui, Id::new("export"), exp);
        let (c0, c1) = if ex.hovered() { (rgba(96, 138, 226, 215), rgba(60, 98, 188, 215)) } else { (rgba(84, 124, 214, 170), rgba(54, 88, 172, 170)) };
        grad_rrect(&paint, exp, 8., c0, c1);
        paint.rect_stroke(exp, 8., Stroke::new(1.0_f32, white(if ex.hovered() { 80 } else { 55 })), StrokeKind::Inside);
        text(&paint, exp.center() + vec2(8., 0.), Align2::CENTER_CENTER, "Export", semibold(13.), Color32::WHITE);
        if ex.clicked() { self.export(&ctx); }
        // upload arrow
        let ac = exp.left_center() + vec2(22., 0.);
        let st = Stroke::new(1.6_f32, Color32::WHITE);
        paint.line_segment([ac + vec2(0., 5.), ac + vec2(0., -6.)], st);
        paint.line_segment([ac + vec2(-3.5, -2.5), ac + vec2(0., -6.)], st);
        paint.line_segment([ac + vec2(3.5, -2.5), ac + vec2(0., -6.)], st);
        paint.line_segment([ac + vec2(-6., 3.), ac + vec2(-6., 8.)], st);
        paint.line_segment([ac + vec2(6., 3.), ac + vec2(6., 8.)], st);
        paint.line_segment([ac + vec2(-6., 8.), ac + vec2(6., 8.)], st);

        // ---- layout
        let tl_h = (h * 0.38).clamp(210., 300.);
        let top = 46.;
        let bot = h - tl_h - 6.;
        let ph = bot - top; // panel height
        let (med_w, ins_w, gap) = (272., 304., 8.);
        let med = rc(8., top, med_w, ph);
        let ins = rc(w - 8. - ins_w, top, ins_w, ph);
        let pre_x = 8. + med_w + gap;
        let pre = rc(pre_x, top, ins.left() - area.left() - gap - pre_x, ph);

        // ---- media panel
        card(&paint, med);
        // library header: traced play icon + title, search sits just below it
        icon(&paint, &icons::LIBRARY, med.min + vec2(24., 24.), 17., INK);
        text(&paint, med.min + vec2(40., 24.), Align2::LEFT_CENTER, "Library", semibold(13.), INK);
        let sb = Rect::from_min_size(med.min + vec2(10., 46.), vec2(med_w - 20., 32.));
        paint.rect_filled(sb, 8., white(14));
        paint.rect_stroke(sb, 8., Stroke::new(1.0_f32, white(28)), StrokeKind::Inside);
        let mc = sb.left_center() + vec2(16., -1.);
        paint.circle_stroke(mc, 5., Stroke::new(1.5_f32, dim()));
        paint.line_segment([mc + vec2(3.5, 3.5), mc + vec2(7., 7.)], Stroke::new(1.5_f32, dim()));
        let search_r = Rect::from_min_max(sb.min + vec2(32., 3.), sb.max - vec2(30., 3.));
        ui.put(search_r, egui::TextEdit::singleline(&mut self.search).frame(egui::Frame::NONE).hint_text("Search media\u{2026}")
            .font(sans(12.)).text_color(INK).vertical_align(egui::Align::Center).desired_width(search_r.width()));
        if !self.search.is_empty() {
            let xr = Rect::from_center_size(sb.right_center() - vec2(15., 0.), vec2(22., 22.));
            let xh = hit(ui, Id::new("search.clear"), xr);
            let col = if xh.hovered() { Color32::WHITE } else { dim() };
            let st = Stroke::new(1.5_f32, col);
            paint.line_segment([xr.center() + vec2(-3.5, -3.5), xr.center() + vec2(3.5, 3.5)], st);
            paint.line_segment([xr.center() + vec2(-3.5, 3.5), xr.center() + vec2(3.5, -3.5)], st);
            if xh.clicked() { self.search.clear(); }
        }
        let imp = Rect::from_min_size(pos2(med.right() - 74., med.top() + 12.), vec2(64., 24.));
        let ih = hit(ui, Id::new("import"), imp);
        paint.rect_filled(imp, 7., rgba(74, 125, 230, if ih.hovered() { 210 } else { 160 }));
        text(&paint, imp.center(), Align2::CENTER_CENTER, "Import", semibold(12.), Color32::WHITE);
        if ih.clicked() { self.import(); }
        let ttl = Rect::from_min_size(pos2(imp.left() - 58., imp.top()), vec2(52., 24.));
        let th = hit(ui, Id::new("title.add"), ttl);
        paint.rect_filled(ttl, 7., white(if th.hovered() { 36 } else { 20 }));
        text(&paint, ttl.center(), Align2::CENTER_CENTER, "Title", semibold(12.), INK);
        if th.clicked() { self.add_title(); }
        th.on_hover_text("Add a title clip at the playhead");

        let cw = (med_w - 20. - 10.) / 2.;
        let ch = cw * 0.66;
        let grid = Rect::from_min_max(med.min + vec2(4., 88.), med.max - vec2(4., 30.));
        let q = self.search.to_lowercase();
        let shown_items: Vec<usize> = (0..self.library.len()).filter(|&i| q.is_empty() || self.library[i].name.to_lowercase().contains(&q)).collect();
        let content = ((shown_items.len() + 1) / 2) as f32 * (ch + 10.) + 4.;
        if ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| grid.contains(p)) { self.lib_scroll += ctx.input(|i| i.smooth_scroll_delta.y); }
        self.lib_scroll = self.lib_scroll.clamp(-(content - grid.height()).max(0.), 0.);
        let gp = paint.with_clip_rect(grid);
        let mut add = None;
        for (n, &i) in shown_items.iter().enumerate() {
            let m = &self.library[i];
            let (cx, cy) = ((n % 2) as f32, (n / 2) as f32);
            let r = Rect::from_min_size(pos2(med.left() + 10. + cx * (cw + 10.), grid.top() + 4. + self.lib_scroll + cy * (ch + 10.)), vec2(cw, ch));
            let vis = r.intersect(grid);
            if vis.width() <= 0. || vis.height() <= 0. { continue; }
            let hv = ui.interact(vis, Id::new(("media", i)), Sense::click());
            if hv.hovered() { ctx.set_cursor_icon(CursorIcon::PointingHand); }
            gp.rect_filled(r, 6., rgba(0, 0, 0, 90));
            if let Some(t) = &m.thumb { media::fit(&gp, t, r.shrink(2.)); }
            else if media::is_audio(&m.path) {
                if let Some(w) = m.waveform.as_deref() { media::draw_waveform(&gp, r.shrink2(vec2(6., 10.)), w, 0., m.duration, rgba(160, 245, 220, 200), true); }
            }
            gp.text(r.left_bottom() + vec2(6., -8.), Align2::LEFT_CENTER, &m.name.chars().take(18).collect::<String>(), sans(10.), rgba(255, 255, 255, 190));
            if hv.hovered() { gp.rect_stroke(r, 6., Stroke::new(1.5_f32, white(110)), StrokeKind::Inside); }
            if self.media == i { gp.rect_stroke(r, 6., Stroke::new(2.0_f32, ACCENT), StrokeKind::Inside); }
            if hv.clicked() { self.media = i; }
            if hv.double_clicked() { add = Some(i); }
            hv.on_hover_text(format!("{}\nDouble-click to add to timeline", m.name));
        }
        if let Some(i) = add { self.add_to_timeline(i); }
        let foot = if !self.status.is_empty() { self.status.chars().take(40).collect() }
                   else if q.is_empty() { if self.library.len() == 1 { "1 item".to_owned() } else { format!("{} items", self.library.len()) } }
                   else { format!("{} of {} items", shown_items.len(), self.library.len()) };
        text(&paint, med.left_bottom() + vec2(14., -16.), Align2::LEFT_CENTER, &foot, sans(11.), dim());

        // ---- preview
        card(&paint, pre);
        let vp = Rect::from_min_max(pre.min + vec2(8., 8.), pre.max - vec2(8., 46.));
        paint.rect_filled(vp, 8., Color32::BLACK);
        // the picture is composited on the GPU (see compose.rs); it already carries
        // transforms, colour, keyframes and transitions
        if let Some(tex) = &self.preview { media::fit(&paint.with_clip_rect(vp), tex, vp); }
        else if let Some(f) = self.shared.current {
            let k = (vp.width() / f.width as f32).min(vp.height() / f.height as f32);
            self.shared.paint(&paint.with_clip_rect(vp), Rect::from_center_size(vp.center(), vec2(f.width as f32, f.height as f32) * k));
        }
        let ty = pre.bottom() - 22.;
        let tc = format!("00:{:02}:{:02}:{:02}", self.head as u32 / 60, self.head as u32 % 60, ((self.head.fract()) * self.preview_fps as f32) as u32);
        text(&paint, pos2(pre.left() + 14., ty), Align2::LEFT_CENTER, &tc, sans(12.), dim());
        let cxm = pre.center().x;
        for (dx, kind) in [(-46f32, 0), (46., 2)] {
            let c = pos2(cxm + dx, ty);
            let r = hit(ui, Id::new(("skip", kind)), Rect::from_center_size(c, vec2(28., 28.)));
            let col = if r.hovered() { Color32::WHITE } else { INK };
            let s = if kind == 0 { -1. } else { 1. };
            paint.add(Shape::convex_polygon(vec![c + vec2(-4. * s, 0.), c + vec2(4. * s, -5.), c + vec2(4. * s, 5.)], col, Stroke::NONE));
            paint.line_segment([c + vec2(-6. * s, -5.), c + vec2(-6. * s, 5.)], Stroke::new(1.6_f32, col));
            if r.clicked() { self.head = if kind == 0 { 0. } else { self.end_of_clips() }; }
        }
        let pc = pos2(cxm, ty);
        let pr = hit(ui, Id::new("play"), Rect::from_center_size(pc, vec2(34., 34.)));
        if pr.clicked() { self.playing = !self.playing; }
        if self.playing {
            paint.rect_filled(Rect::from_center_size(pc + vec2(-4., 0.), vec2(4., 14.)), 1.5, Color32::WHITE);
            paint.rect_filled(Rect::from_center_size(pc + vec2(4., 0.), vec2(4., 14.)), 1.5, Color32::WHITE);
        } else {
            paint.add(Shape::convex_polygon(vec![pc + vec2(-5., -8.), pc + vec2(-5., 8.), pc + vec2(8., 0.)], Color32::WHITE, Stroke::NONE));
        }
        let fc = pos2(pre.right() - 24., ty);
        let fr = hit(ui, Id::new("full"), Rect::from_center_size(fc, vec2(28., 28.)));
        if fr.clicked() { self.fullscreen = true; ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true)); }
        let fr = fr.on_hover_text("Full screen (Esc to leave)");
        let fcol = if fr.hovered() { Color32::WHITE } else { INK };
        for (sx, sy) in [(-1., -1.), (1., -1.), (-1., 1.), (1., 1.)] {
            let k = fc + vec2(7. * sx, 7. * sy);
            paint.line_segment([k, k - vec2(4. * sx, 0.)], Stroke::new(1.5_f32, fcol));
            paint.line_segment([k, k - vec2(0., 4. * sy)], Stroke::new(1.5_f32, fcol));
        }

        // playback resolution / frame rate (Stella's preview quality + fps dropdowns)
        {
            let chips: [(u8, String, f32); 2] = [(1, format!("{}p", self.preview_res), 58.), (2, format!("{} fps", self.preview_fps), 64.)];
            let mut right = fc.x - 24.;
            let mut picked: Option<(u8, usize)> = None;
            for (kind, label, wd) in chips {
                let chip = Rect::from_min_size(pos2(right - wd, ty - 12.), vec2(wd, 24.));
                right = chip.left() - 6.;
                let r = hit(ui, Id::new(("pvchip", kind)), chip);
                let open = self.menu == kind;
                paint.rect_filled(chip, 6., white(if open || r.hovered() { 34 } else { 18 }));
                text(&paint, chip.center(), Align2::CENTER_CENTER, &label, sans(11.), Color32::WHITE);
                if r.clicked() { self.menu = if open { 0 } else { kind }; }
                if open {
                    let n = if kind == 1 { media::PREVIEW_RES.len() } else { media::PREVIEW_FPS.len() };
                    let menu = Rect::from_min_size(pos2(chip.left(), chip.top() - 6. - n as f32 * 26.), vec2(wd, n as f32 * 26.));
                    card(&paint, menu);
                    for i in 0..n {
                        let row = Rect::from_min_size(menu.min + vec2(0., i as f32 * 26.), vec2(wd, 26.));
                        let (name, current) = if kind == 1 { (format!("{}p", media::PREVIEW_RES[i]), media::PREVIEW_RES[i] == self.preview_res) }
                                              else { (format!("{} fps", media::PREVIEW_FPS[i]), media::PREVIEW_FPS[i] == self.preview_fps) };
                        let rr = hit(ui, Id::new(("pvopt", kind, i)), row);
                        if rr.hovered() { paint.rect_filled(row.shrink(2.), 5., white(26)); }
                        text(&paint, row.center(), Align2::CENTER_CENTER, &name, sans(11.), if current { BLUE_ACCENT } else { Color32::WHITE });
                        if rr.clicked() { picked = Some((kind, i)); }
                    }
                }
            }
            if let Some((kind, i)) = picked {
                if kind == 1 { self.preview_res = media::PREVIEW_RES[i]; } else { self.preview_fps = media::PREVIEW_FPS[i]; }
                self.menu = 0;
                self.shown = None;
            } else if self.menu != 0 && ctx.input(|i| i.pointer.any_click()) && !ctx.input(|i| i.pointer.interact_pos()).is_some_and(|p| pre.contains(p) && p.y > pre.bottom() - 46. - 90.) {
                self.menu = 0;
            }
        }

        // ---- inspector (page depends on the selected tab)
        self.inspector(ui, &paint, ins);

        // ---- timeline toolbar
        let tl_top = h - tl_h;
        for i in 0..3 {
            let r = rc(14. + 36. * i as f32, tl_top + 2., 34., 34.);
            let hv = hit(ui, Id::new(("tool", i)), r);
            if hv.hovered() { paint.rect_filled(r, 7., white(18)); }
            if hv.clicked() { self.tool = i; }
            let on = self.tool == i;
            tool_icon(&paint, i, r.center(), if on { Color32::WHITE } else { dim() });
            if on { paint.rect_filled(Rect::from_center_size(pos2(r.center().x, r.bottom() - 1.), vec2(20., 2.)), 1., ACCENT); }
        }
        for i in 0..5 {
            let r = rc(w - 20. - 48. * (5 - i) as f32, tl_top + 2., 44., 34.);
            let hv = hit(ui, Id::new(("tab", i)), r);
            if hv.hovered() { paint.rect_filled(r, 7., white(18)); }
            if hv.clicked() { self.tab = i; }
            tab_icon(&paint, i, r.center(), if self.tab == i { Color32::WHITE } else { INK });
            if self.tab == i { paint.rect_filled(Rect::from_center_size(pos2(r.center().x, r.bottom() - 1.), vec2(20., 2.)), 1., ACCENT); }
        }

        // ---- timeline body
        let body = rc(8., tl_top + 40., w - 16., tl_h - 48.);
        paint.rect_filled(body, 10., rgba(0, 0, 0, 55));
        paint.rect_stroke(body, 10., Stroke::new(1.0_f32, white(18)), StrokeKind::Inside);
        let (lab_w, ruler_h) = (118., 30.);
        let tx0 = body.left() + lab_w;
        let len = self.length();
        let view_w = (body.right() - tx0 - 24.).max(1.);
        let base = view_w / len;
        // wheel scrolls, Ctrl+wheel (or pinch) zooms around the pointer
        if let Some(p) = ctx.input(|i| i.pointer.hover_pos()).filter(|p| body.contains(*p)) {
            let (scroll, z) = ctx.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
            if z != 1. {
                let at = self.pan + (p.x - tx0).max(0.) / (base * self.zoom);
                self.zoom = (self.zoom * z).clamp(1., 40.);
                self.pan = at - (p.x - tx0).max(0.) / (base * self.zoom);
            }
            self.pan -= (scroll.x + scroll.y) / (base * self.zoom);
        }
        let pps = base * self.zoom;
        self.pan = self.pan.clamp(0., (len - view_w / pps).max(0.));
        let t0 = tx0 - self.pan * pps; // screen x of 0:00
        let area = Rect::from_min_max(pos2(tx0 - 6., body.top()), body.max);
        let tp = paint.with_clip_rect(area);
        // ruler
        let ruler = Rect::from_min_size(pos2(tx0, body.top()), vec2(body.right() - tx0, ruler_h));
        let rr = ui.interact(ruler, Id::new("ruler"), Sense::click_and_drag());
        if rr.dragged() || rr.clicked() {
            if let Some(pt) = rr.interact_pointer_pos() { self.head = ((pt.x - t0) / pps).clamp(0., len); }
        }
        let step = (len / self.zoom / 30.).ceil().max(1.) as u32;
        for s in (0..=len as u32).step_by(step as usize) {
            let x = t0 + s as f32 * pps;
            let major = s % (5 * step) == 0;
            tp.line_segment([pos2(x, ruler.bottom() - if major { 8. } else { 4. }), pos2(x, ruler.bottom())], Stroke::new(1.0_f32, white(if major { 70 } else { 36 })));
            if major && (pps * 5. * step as f32 > 56. || s % (10 * step) == 0) { text(&tp, pos2(x, ruler.top() + 12.), Align2::CENTER_CENTER, &format!("00:{:02}:{:02}", s / 60, s % 60), sans(11.), dim()); }
        }
        // tracks
        // lanes: V1 plus every used video lane (highest on top), A1 plus every used audio lane,
        // and one spare lane while a clip is being dragged so it can be dropped on a new row
        use pluto_timeline_core::TrackId as T;
        let dragging_kind = self.drag_state.as_ref().filter(|d| d.part == 0).map(|d| d.orig[0].track.is_video());
        let used = |t: T| self.timeline.clips.iter().any(|c| c.track == t);
        let vids = [T::V1, T::V2, T::V3, T::V4, T::V5, T::V6];
        let auds = [T::A1, T::A2, T::A3, T::A4, T::A5, T::A6];
        let top_used = |set: &[T; 6]| set.iter().rposition(|t| used(*t)).unwrap_or(0);
        let mut vcount = top_used(&vids) + 1;
        let mut acount = top_used(&auds) + 1;
        if dragging_kind == Some(true) { vcount = (vcount + 1).min(6); }
        if dragging_kind == Some(false) { acount = (acount + 1).min(6); }
        let avail = (body.bottom() - (body.top() + ruler_h + 6.) - 14. - 8.).max(60.);
        let want = vcount as f32 * 56. + acount as f32 * 44. + (vcount + acount) as f32 * 6.;
        let k = (avail / want).min(1.);
        let (vh, ah) = (56. * k, 44. * k);
        let mut lanes: Vec<(T, f32, f32)> = Vec::new();
        let mut yy = body.top() + ruler_h + 6.;
        for i in (0..vcount).rev() { lanes.push((vids[i], yy, vh)); yy += vh + 6.; }
        yy += 2.;
        for i in 0..acount { lanes.push((auds[i], yy, ah)); yy += ah + 6.; }
        self.pps = pps;
        for (t, ly, lh) in &lanes {
            paint.rect_filled(Rect::from_min_size(pos2(body.left() + 1., ly - 3.), vec2(body.width() - 2., lh + 6.)), 0., white(7));
            let cy = ly + lh / 2.;
            let label = format!("{}{}", if t.is_video() { "V" } else { "A" }, t.sort_index() % 6 + 1);
            let li = t.sort_index().min(11);
            // eye (video lane: show / hide) or speaker (audio lane: sound / mute)
            let er = Rect::from_center_size(pos2(body.left() + 26., cy), vec2(24., 24.));
            let eh = hit(ui, Id::new(("lane.eye", li)), er);
            if eh.clicked() { self.lane_off[li] = !self.lane_off[li]; self.shown = None; }
            let eh = eh.on_hover_text(match (t.is_video(), self.lane_off[li]) {
                (true, false) => "Hide this track", (true, true) => "Show this track",
                (false, false) => "Mute this track", (false, true) => "Unmute this track" });
            let ecol = if self.lane_off[li] { white(70) } else if eh.hovered() { Color32::WHITE } else { INK };
            if t.is_video() { panels::eye(&paint, er.center(), ecol); } else { speaker(&paint, er.center(), ecol); }
            if self.lane_off[li] { paint.line_segment([er.center() + vec2(-7., 6.), er.center() + vec2(7., -6.)], Stroke::new(1.5_f32, ecol)); }
            text(&paint, pos2(body.left() + 46., cy), Align2::LEFT_CENTER, &label, sans(11.), if self.lane_off[li] { white(70) } else { dim() });
            // lock: a locked track cannot be dragged, trimmed, split or deleted
            let lr = Rect::from_center_size(pos2(body.left() + 92., cy), vec2(24., 24.));
            let lh = hit(ui, Id::new(("lane.lock", li)), lr);
            if lh.clicked() { self.lane_locked[li] = !self.lane_locked[li]; }
            lh.on_hover_text(if self.lane_locked[li] { "Unlock this track" } else { "Lock this track" });
            lock(&paint, pos2(body.left() + 92., cy), if self.lane_locked[li] { BLUE_ACCENT } else { white(80) }, self.lane_locked[li]);
        }
        let lane_y = |t: T| lanes.iter().find(|l| l.0 == t).map(|l| (l.1, l.2));
        let lane_at = |y: f32, video: bool| lanes.iter().find(|l| l.0.is_video() == video && y >= l.1 - 3. && y <= l.1 + l.2 + 3.).map(|l| l.0);
        let mut drag: Option<(String, f64, Option<T>)> = None;
        let mut begin: Option<(String, i8)> = None;
        let mut dropped = None;
        let mut cut = None;
        let mut detach_id: Option<String> = None;
        let mut separate_id: Option<String> = None;
        let mut orb_drag: Option<(&'static str, usize, f32, f32)> = None;
        let mut orb_preset: Option<(&'static str, usize)> = None;
        let mut orb_delete: Option<(&'static str, usize)> = None;
        let mut jump_head: Option<f32> = None;

        // Snapshot clip list for rendering so we can interact with orbs cleanly
        let clips_snap = self.timeline.clips.clone();
        for clip in &clips_snap {
            let is_video = clip.track.is_video();
            let Some((cy, ch)) = lane_y(clip.track) else { continue };
            let r = Rect::from_min_size(pos2(t0 + clip.start as f32 * pps, cy), vec2(clip.duration as f32 * pps, ch));
            let vis = r.intersect(area);
            if vis.width() <= 0. || vis.height() <= 0. { continue; }

            let path = clip.extra.get("path").and_then(|v| v.as_str());
            let media_item = self.library.iter().find(|m| Some(m.path.as_str()) == path);
            let audio_detached = clip.extra.get("audioDetached").and_then(|v| v.as_bool()).unwrap_or(false);
            let has_wave = media_item.and_then(|m| m.waveform.as_ref()).is_some_and(|w| !w.is_empty());
            let show_embedded_wave = is_video && !audio_detached && has_wave;

            let is_text = clip.extra.contains_key("text");
            let li = clip.track.sort_index().min(11);
            let locked = self.lane_locked[li];

            // Clip background + filmstrip thumbnails / waveform
            tp.rect_filled(r, 6., if is_text { rgba(150, 100, 215, 135) } else if is_video { rgba(80, 120, 200, 110) } else { rgba(45, 145, 130, 115) });
            let inside = paint.with_clip_rect(r.shrink(2.).intersect(area));

            if is_video {
                if let Some(m) = media_item {
                    let tile_w = (ch * 16. / 9.).clamp(48., 110.);
                    let mut tx = r.left();
                    let off = edit::offset(clip);
                    while tx < r.right() {
                        let tw = tile_w.min(r.right() - tx);
                        let tile_r = Rect::from_min_size(pos2(tx, r.top()), vec2(tw, ch));
                        if tile_r.intersects(area) {
                            let frac = ((tx + tw * 0.5 - r.left()) / r.width().max(1.)) as f64;
                            let t_src = off + frac * clip.duration;
                            let tex = if !m.thumbs.is_empty() {
                                m.thumbs.iter()
                                    .min_by(|a, b| (a.0 - t_src).abs().total_cmp(&(b.0 - t_src).abs()))
                                    .map(|(_, t)| t)
                            } else {
                                m.thumb.as_ref()
                            };
                            if let Some(t) = tex {
                                media::fill(&inside, t, tile_r);
                            }
                        }
                        tx += tile_w;
                    }
                    // subtle dark scrim so labels & keyframe orbs stay legible
                    inside.rect_filled(r, 0., rgba(12, 16, 24, 65));
                }
                if show_embedded_wave {
                    if let Some(peaks) = media_item.and_then(|m| m.waveform.as_deref()) {
                        let wave_h = 18f32.min(ch * 0.35);
                        let wr = Rect::from_min_max(pos2(r.left(), r.bottom() - wave_h), r.max);
                        inside.rect_filled(wr, 0., rgba(0, 0, 0, 105));
                        media::draw_waveform(&inside, wr.shrink2(vec2(2., 1.)), peaks, edit::offset(clip), clip.duration, rgba(130, 210, 255, 220), false);
                    }
                }
            } else if let Some(peaks) = media_item.and_then(|m| m.waveform.as_deref()) {
                media::draw_waveform(&inside, r.shrink2(vec2(2., 4.)), peaks, edit::offset(clip), clip.duration, rgba(160, 245, 220, 230), true);
            }

            if is_text { text(&inside, r.left_top() + vec2(10., 13.), Align2::LEFT_CENTER, "T", semibold(13.), rgba(255, 255, 255, 220)); }
            text(&inside, r.left_bottom() + vec2(6., if show_embedded_wave { -24. } else { -9. }), Align2::LEFT_CENTER, &clip.label, sans(11.), INK);
            if let Some(kind) = clip.extra.get("transitionOut").and_then(|t| t["type"].as_str()) {
                text(&inside, r.right_top() + vec2(-6., 10.), Align2::RIGHT_CENTER, &format!("\u{2192} {kind}"), sans(10.), rgba(255, 255, 255, 200));
            }
            if clip.linked_clip_id.is_some() {
                text(&inside, r.left_top() + vec2(6., 9.), Align2::LEFT_CENTER, "LINK", sans(9.), rgba(160, 220, 255, 190));
            }

            let on = self.selected.as_deref() == Some(clip.id.as_str());

            // Inline keyframe curve + orbs on the selected video clip (for the clicked property)
            let mut orb_busy = false;
            if on && is_video {
                let kf_key = if !self.graph_sel.is_empty() && self.keys.get(self.graph_sel).is_some_and(|v| !v.is_empty()) {
                    self.graph_sel
                } else if self.graph_sel.is_empty() {
                    inspect::KF_PROPS.iter().find(|p| self.keys.get(p.kf).is_some_and(|v| !v.is_empty())).map_or("", |p| p.kf)
                } else {
                    self.graph_sel
                };
                if !kf_key.is_empty() {
                    if let Some(raw_keys) = self.keys.get(kf_key) {
                        if !raw_keys.is_empty() {
                            let mut indexed: Vec<(usize, f32, f32)> = raw_keys.iter().enumerate().map(|(i, &(t, v))| (i, t, v)).collect();
                            indexed.sort_by(|a, b| a.1.total_cmp(&b.1));
                            let sorted_vals: Vec<(f32, f32)> = indexed.iter().map(|&(_, t, v)| (t, v)).collect();
                            let preset = *self.preset_of.get(kf_key).unwrap_or(&0);
                            let y_top = r.top() + 8.;
                            let y_bot = r.bottom() - if show_embedded_wave { 22. } else { 8. };
                            let y_span = (y_bot - y_top).max(1.);
                            let y_of = |v: f32| y_bot - v.clamp(0., 1.) * y_span;
                            let v_of = |y: f32| ((y_bot - y) / y_span).clamp(0., 1.);
                            let orb_col = inspect::kf_prop(kf_key).map_or(rgba(245, 165, 65, 255), |p| Color32::from_rgb(p.color.0, p.color.1, p.color.2));

                            // Draw curve across the clip
                            let pts: Vec<Pos2> = (0..=64).map(|k| {
                                let t = clip.start as f32 + (clip.duration as f32) * (k as f32 / 64.);
                                pos2(t0 + t * pps, y_of(graph::sample(&sorted_vals, preset, t)))
                            }).collect();
                            inside.add(Shape::line(pts, Stroke::new(1.5_f32, orb_col)));

                            // Interactive orbs
                            for &(orig_idx, kt, kv) in &indexed {
                                if kt < clip.start as f32 - 0.05 || kt > clip.end() as f32 + 0.05 { continue; }
                                let pos = pos2(t0 + kt * pps, y_of(kv));
                                let orb_r = Rect::from_center_size(pos, vec2(16., 16.)).intersect(area);
                                if orb_r.width() <= 0. || orb_r.height() <= 0. { continue; }
                                let orb = ui.interact(orb_r, Id::new(("kf_orb", &clip.id, kf_key, orig_idx)), Sense::click_and_drag());
                                if orb.hovered() || orb.dragged() || orb.secondary_clicked() {
                                    orb_busy = true;
                                    ctx.set_cursor_icon(CursorIcon::Grab);
                                }
                                if orb.clicked() { jump_head = Some(kt); }
                                if orb.dragged() {
                                    if let Some(pt) = orb.interact_pointer_pos() {
                                        let nt = ((pt.x - t0) / pps).clamp(clip.start as f32, clip.end() as f32);
                                        let nv = v_of(pt.y);
                                        orb_drag = Some((kf_key, orig_idx, nt, nv));
                                        jump_head = Some(nt);
                                    }
                                }
                                orb.context_menu(|ui| {
                                    ui.label(inspect::kf_prop(kf_key).map_or("Easing", |p| p.label));
                                    ui.separator();
                                    for (pi, pname) in graph::PRESETS.iter().enumerate() {
                                        let active = preset == pi;
                                        if ui.selectable_label(active, *pname).clicked() {
                                            orb_preset = Some((kf_key, pi));
                                            ui.close();
                                        }
                                    }
                                    ui.separator();
                                    if ui.button("Delete Keyframe").clicked() {
                                        orb_delete = Some((kf_key, orig_idx));
                                        ui.close();
                                    }
                                });
                                let rad = if orb.hovered() || orb.dragged() { 6.5 } else { 5.2 };
                                inside.circle(pos, rad, orb_col, Stroke::new(1.5_f32, Color32::WHITE));
                            }
                        }
                    }
                }
            }

            // Clip interaction (skip drag if user is grabbing an orb)
            let hv = ui.interact(vis, Id::new(("clip", &clip.id)), Sense::click_and_drag());
            if hv.clicked() || hv.drag_started() { self.selected = Some(clip.id.clone()); }
            if locked {
                if hv.hovered() { ctx.set_cursor_icon(CursorIcon::NotAllowed); }
            } else if self.tool == 1 {
                if hv.hovered() && !orb_busy { ctx.set_cursor_icon(CursorIcon::Crosshair); }
                if hv.clicked() && !orb_busy { if let Some(p) = hv.interact_pointer_pos() { cut = Some((clip.id.clone(), ((p.x - t0) / pps) as f64)); } }
            } else if !orb_busy {
                let part_at = |x: f32| -> i8 { if x < r.left() + 8. { -1 } else if x > r.right() - 8. { 1 } else { 0 } };
                if let Some(p) = hv.hover_pos() { ctx.set_cursor_icon(if part_at(p.x) == 0 { CursorIcon::Grab } else { CursorIcon::ResizeHorizontal }); }
                let key = Id::new(("part", &clip.id));
                if hv.drag_started() {
                    let x = ctx.input(|i| i.pointer.press_origin()).map_or(r.center().x, |p| p.x);
                    ctx.data_mut(|d| d.insert_temp(key, part_at(x)));
                    begin = Some((clip.id.clone(), part_at(x)));
                }
                if hv.dragged() {
                    let under = hv.interact_pointer_pos().and_then(|p| lane_at(p.y, is_video));
                    drag = Some((clip.id.clone(), (hv.drag_delta().x / pps) as f64, under));
                }
                if hv.drag_stopped() { dropped = Some(clip.id.clone()); }
            }
            if !orb_busy && !locked {
                hv.context_menu(|ui| {
                    if is_video && !audio_detached && has_wave {
                        if ui.button("Detach Audio").clicked() {
                            detach_id = Some(clip.id.clone());
                            ui.close();
                        }
                    }
                    if clip.linked_clip_id.is_some() {
                        if ui.button("Separate Audio").clicked() {
                            separate_id = Some(clip.id.clone());
                            ui.close();
                        }
                    }
                });
            }

            if self.lane_off[li] { tp.rect_filled(r, 6., rgba(10, 12, 16, 150)); }
            if locked {
                tp.rect_filled(r, 6., rgba(10, 12, 16, 70));
                lock(&tp, r.right_top() + vec2(-12., 12.), white(150), true);
            }
            tp.rect_stroke(r, 6., Stroke::new(if on { 2.0_f32 } else { 1.0_f32 }, if on { ACCENT } else { white(50) }), StrokeKind::Inside);
        }

        if let Some((k, idx, nt, nv)) = orb_drag {
            if let Some(vec) = self.keys.get_mut(k) {
                if let Some(item) = vec.get_mut(idx) {
                    *item = (nt, nv);
                    self.shown = None;
                    ctx.request_repaint();
                }
            }
        }
        if let Some((k, p)) = orb_preset { self.preset_of.insert(k, p); self.shown = None; ctx.request_repaint(); }
        if let Some((k, idx)) = orb_delete {
            if let Some(vec) = self.keys.get_mut(k) {
                if idx < vec.len() { vec.remove(idx); self.shown = None; ctx.request_repaint(); }
            }
        }
        if let Some(t) = jump_head { self.head = t; }
        if let Some((id, part)) = begin { self.begin_drag(&id, part); }
        if let Some((_, dt, under)) = drag { self.update_drag(dt, under); }
        if dropped.is_some() { self.finish_drag(); }
        if let Some((id, at)) = cut { self.split(&id, at); }
        if let Some(id) = detach_id { self.detach_audio(&id); }
        if let Some(id) = separate_id { self.separate_audio(&id); }
        // hand tool: laid over the clips so dragging only pans
        if self.tool == 2 {
            let hr = Rect::from_min_max(pos2(tx0, ruler.bottom()), body.max);
            let hv = ui.interact(hr, Id::new("hand"), Sense::click_and_drag());
            if hv.dragged() {
                self.pan -= hv.drag_delta().x / pps;
                ctx.set_cursor_icon(CursorIcon::Grabbing);
                ctx.request_repaint();
            } else if hv.hovered() {
                ctx.set_cursor_icon(CursorIcon::Grab);
            }
        }
        // playhead
        let hx = t0 + self.head * pps;
        tp.line_segment([pos2(hx, ruler.bottom() - 4.), pos2(hx, body.bottom() - 2.)], Stroke::new(1.5_f32, PLAYHEAD));
        tp.circle_filled(pos2(hx, ruler.bottom() - 6.), 5., ACCENT);
        tp.circle_stroke(pos2(hx, ruler.bottom() - 6.), 5., Stroke::new(1.0_f32, white(120)));

        // ---- resize grip
        for i in 0..3 {
            for j in 0..(3 - i) {
                paint.circle_filled(area.min + vec2(w - 6. - j as f32 * 4., h - 6. - i as f32 * 4.), 1., white(70));
            }
        }
        let grip = ui.interact(rc(w - 18., h - 18., 18., 18.), Id::new("grip"), Sense::click_and_drag());
        if grip.hovered() { ctx.set_cursor_icon(CursorIcon::ResizeNwSe); }
        if grip.drag_started() { ctx.send_viewport_cmd(ViewportCommand::BeginResize(egui::viewport::ResizeDirection::SouthEast)); }
    }
}

impl Editor {
    /// Full-screen preview: the picture fills the screen, click plays or pauses, Esc or a
    /// double-click leaves. The control strip shows while the pointer moves.
    fn fullscreen_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, area: Rect) {
        let paint = ui.painter().clone();
        paint.rect_filled(area, 0., Color32::BLACK);
        if let Some(tex) = &self.preview { media::fit(&paint, tex, area); }
        else if let Some(f) = self.shared.current {
            let k = (area.width() / f.width as f32).min(area.height() / f.height as f32);
            self.shared.paint(&paint, Rect::from_center_size(area.center(), vec2(f.width as f32, f.height as f32) * k));
        }
        let res = ui.interact(area, Id::new("fs.area"), Sense::click());
        let leave = res.double_clicked() || ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if res.clicked() && !leave { self.playing = !self.playing; }

        let now = ctx.input(|i| i.time);
        let key = Id::new("fs.moved");
        if ctx.input(|i| i.pointer.velocity().length() > 2. || i.pointer.any_down()) { ctx.data_mut(|d| d.insert_temp(key, now)); }
        let moved = ctx.data(|d| d.get_temp::<f64>(key)).unwrap_or(now);
        if now - moved < 2.5 {
            let bar = Rect::from_min_max(pos2(area.left(), area.bottom() - 54.), area.max);
            paint.rect_filled(bar, 0., rgba(0, 0, 0, 150));
            let total = self.end_of_clips().max(0.001);
            let tc = format!("00:{:02}:{:02}  /  00:{:02}:{:02}", self.head as u32 / 60, self.head as u32 % 60, total as u32 / 60, total as u32 % 60);
            text(&paint, bar.left_center() + vec2(18., 6.), Align2::LEFT_CENTER, &tc, sans(12.), INK);
            text(&paint, bar.right_center() + vec2(-18., 6.), Align2::RIGHT_CENTER, "Esc to leave", sans(11.), dim());
            let track = Rect::from_min_max(pos2(bar.left() + 18., bar.top() + 12.), pos2(bar.right() - 18., bar.top() + 14.));
            paint.rect_filled(track, 1., white(50));
            let frac = (self.head / total).clamp(0., 1.);
            paint.rect_filled(Rect::from_min_max(track.min, pos2(track.left() + track.width() * frac, track.bottom())), 1., ACCENT);
            ctx.request_repaint_after(std::time::Duration::from_millis(400));
        } else if !res.hovered() || self.playing {
            ctx.set_cursor_icon(CursorIcon::None);
        }
        if leave {
            self.fullscreen = false;
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
    }
}

// ---- acrylic / blur (copied from Echo) ----------------------------------------

#[cfg(windows)]
fn acrylic(hwnd: *mut core::ffi::c_void) -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
    #[repr(C)]
    struct Accent { state: i32, flags: i32, color: u32, anim: i32 }
    #[repr(C)]
    struct Data { attr: i32, data: *mut core::ffi::c_void, size: usize }
    type SetWca = unsafe extern "system" fn(*mut core::ffi::c_void, *mut Data) -> i32;
    unsafe {
        let user32 = LoadLibraryA(b"user32.dll\0".as_ptr());
        if user32.is_null() { return false; }
        let Some(f) = GetProcAddress(user32, b"SetWindowCompositionAttribute\0".as_ptr()) else { return false };
        let f: SetWca = std::mem::transmute(f);
        let (r, g, b, a) = FROST;
        let mut acc = Accent { state: 4, flags: 2, color: (a as u32) << 24 | (b as u32) << 16 | (g as u32) << 8 | r as u32, anim: 0 };
        let mut d = Data { attr: 19, data: (&mut acc as *mut Accent).cast(), size: std::mem::size_of::<Accent>() };
        f(hwnd, &mut d) != 0
    }
}

/// Turns on the OS blur. False means paint an opaque panel instead.
fn blur(_cc: &eframe::CreationContext) -> bool {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
        if let Ok(RawWindowHandle::Win32(h)) = _cc.window_handle().map(|h| h.as_raw()) {
            let hwnd = h.hwnd.get() as *mut core::ffi::c_void;
            let (round, dark): (i32, i32) = (2, 1); // 33 = rounded corners (Win 11), 20 = dark mode
            unsafe {
                DwmSetWindowAttribute(hwnd as _, 33, (&round as *const i32).cast(), 4);
                DwmSetWindowAttribute(hwnd as _, 20, (&dark as *const i32).cast(), 4);
            }
            return acrylic(hwnd);
        }
        return false;
    }
    #[cfg(target_os = "macos")]
    return window_vibrancy::apply_vibrancy(_cc, window_vibrancy::NSVisualEffectMaterial::HudWindow, None, Some(12.)).is_ok();
    #[allow(unreachable_code)]
    false
}

/// Segoe UI (regular / light / semibold) when it exists.
fn fonts(ctx: &egui::Context) {
    let mut fd = egui::FontDefinitions::default();
    let base = fd.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let dir = std::path::Path::new("C:\\Windows\\Fonts");
    let mut load = |file: &str, key: &str| -> bool {
        match std::fs::read(dir.join(file)) {
            Ok(bytes) => { fd.font_data.insert(key.to_string(), egui::FontData::from_owned(bytes).into()); true }
            Err(_) => false,
        }
    };
    let (reg, lig, sem) = (load("segoeui.ttf", "segoe"), load("segoeuil.ttf", "segoe-light"), load("seguisb.ttf", "segoe-semibold"));
    let with = |first: Option<&str>| -> Vec<String> {
        let mut v: Vec<String> = first.map(|k| vec![k.to_string()]).unwrap_or_default();
        v.extend(base.iter().cloned());
        v
    };
    fd.families.insert(FontFamily::Proportional, with(if reg { Some("segoe") } else { None }));
    fd.families.insert(FontFamily::Name("light".into()), with(if lig { Some("segoe-light") } else if reg { Some("segoe") } else { None }));
    fd.families.insert(FontFamily::Name("semibold".into()), with(if sem { Some("segoe-semibold") } else if reg { Some("segoe") } else { None }));
    ctx.set_fonts(fd);
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_inner_size([1100., 680.])
            .with_min_inner_size([900., 560.])
            .with_resizable(true)
            .with_decorations(false)
            .with_transparent(true),
        ..Default::default()
    };
    eframe::run_native(APP_NAME, options, Box::new(|cc| {
        fonts(&cc.egui_ctx);
        shared_preview::register_host_context();
        let (jobs, done) = media::worker(cc.egui_ctx.clone());
        jobs.send(media::Job::FxThumbs).ok();
        let mut editor = Editor { glass: blur(cc), jobs: Some(jobs), done: Some(done), ..Default::default() };
        // files given on the command line (or "Open with") start the project
        let files: Vec<std::path::PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
        if !files.is_empty() {
            let first = editor.library.len();
            editor.import_paths(files);
            for i in first..editor.library.len() { editor.add_to_timeline(i); }
        }
        Ok(Box::new(editor))
    }))
}
