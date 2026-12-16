// Text tab (inspector page 4) and title clips. The words and the font are stored on the clip
// (`extra["text"]`); size, colour and style are ordinary inspector controls (inspect.rs) that
// reach the renderer in text.rs through `props.text`.
use super::*;
use crate::inspect::{self as ins};
use crate::panels::*;
use pluto_timeline_core::{Clip, TrackId};
use serde_json::json;

fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let h: String = s.trim().trim_start_matches('#').chars().filter(|c| c.is_ascii_hexdigit()).collect();
    let h = match h.len() { 3 => h.chars().flat_map(|c| [c, c]).collect::<String>(), 6 => h, _ => return None };
    let v = u32::from_str_radix(&h, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

impl Editor {
    fn selected_clip_index(&self) -> Option<usize> {
        let id = self.selected.as_ref()?;
        self.timeline.clips.iter().position(|c| &c.id == id && c.extra.contains_key("text"))
    }

    /// Adds a title clip at the playhead on the first free video track above V1 (V1 if all are busy).
    pub fn add_title(&mut self) {
        let (start, dur) = (self.head as f64, 5.0);
        let free = |t: TrackId| !self.timeline.clips.iter().any(|c| c.track == t && c.start < start + dur - 1e-6 && c.end() > start + 1e-6);
        let Some(track) = [TrackId::V2, TrackId::V3, TrackId::V4, TrackId::V5, TrackId::V6, TrackId::V1].into_iter().find(|t| free(*t)) else {
            self.status = "No free video track at the playhead".into();
            return;
        };
        self.next_id += 1;
        let id = format!("clip{}", self.next_id);
        let mut clip = Clip { id: id.clone(), track, start, duration: dur, label: "Title".into(), linked_clip_id: None, extra: Default::default() };
        clip.extra.insert("text".into(), json!({ "content": "Title", "font": crate::text::default_font() }));
        match self.timeline.add_clip(clip) {
            Ok(()) => { self.selected = Some(id); self.tab = 4; self.status = "Title added".into(); self.shown = None; }
            Err(e) => self.status = format!("Could not add the title: {e:?}"),
        }
    }

    /// Picks entry `i` of the font list for the selected title.
    pub(crate) fn set_font(&mut self, i: usize) {
        let Some(name) = self.fonts_list.get(i).cloned() else { return };
        if let Some(k) = self.selected_clip_index() {
            if let Some(t) = self.timeline.clips[k].extra.get_mut("text") { t["font"] = json!(name); }
        }
        self.shown = None;
    }

    pub(crate) fn tab_text(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        if self.selected_clip_index().is_none() { return; }
        if self.section(ui, c, 16, "Text", 0) { self.text_box(ui, c); }
        c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
        c.y += 8.;
        if self.section(ui, c, 17, "Font", 0) {
            self.font_picker(ui, c);
            self.srow(ui, c, &ins::TEXT_SIZE, None, None);
            self.style_buttons(ui, c);
        }
        c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
        c.y += 8.;
        if self.section(ui, c, 18, "Color", 0) { self.text_color(ui, c); }
        c.p.rect_filled(Rect::from_min_size(c.at(10., 4.), vec2(c.w - 20., 1.)), 0., white(22));
        c.y += 8.;
        if self.section(ui, c, 19, "Style", 0) {
            self.srow(ui, c, &ins::TEXT_OPACITY, None, None);
            self.srow(ui, c, &ins::TEXT_SPACING, None, None);
            self.srow(ui, c, &ins::TEXT_LINE, None, None);
            self.toggle_row(ui, c, ins::TEXT_FLAGS[3], "Outline", ins::TEXT_FLAG_DEFAULTS[3]);
            self.toggle_row(ui, c, ins::TEXT_FLAGS[4], "Shadow", ins::TEXT_FLAG_DEFAULTS[4]);
            self.toggle_row(ui, c, ins::TEXT_FLAGS[5], "Background", ins::TEXT_FLAG_DEFAULTS[5]);
        }
        c.y += 10.;
    }

    /// The words of the title: a multi-line box, edited in place.
    fn text_box(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        let h = 112.;
        let Some(k) = self.selected_clip_index() else { c.y += h; return };
        let r = Rect::from_min_size(c.at(16., 4.), vec2(c.w - 32., h - 12.));
        if c.seen(r) {
            c.p.rect_filled(r, 8., rgba(0, 0, 0, 70));
            c.p.rect_stroke(r, 8., Stroke::new(1.0_f32, white(36)), StrokeKind::Inside);
            let id = self.timeline.clips[k].id.clone();
            let mut content = self.timeline.clips[k].extra.get("text").and_then(|t| t["content"].as_str()).unwrap_or_default().to_owned();
            let edit = egui::TextEdit::multiline(&mut content).id(Id::new(("title.words", &id))).frame(egui::Frame::NONE).font(sans(13.)).text_color(INK)
                .hint_text("Type your title").desired_width(r.width() - 16.).desired_rows(4).margin(egui::Margin::same(8));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r));
            child.set_clip_rect(r.intersect(c.area));
            let res = child.put(r, edit);
            if res.changed() {
                let first = content.lines().find(|l| !l.trim().is_empty()).unwrap_or("Title").chars().take(28).collect::<String>();
                let clip = &mut self.timeline.clips[k];
                if let Some(t) = clip.extra.get_mut("text") { t["content"] = json!(content); }
                clip.label = first;
                self.shown = None;
            }
        }
        c.y += h;
    }

    fn font_picker(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        let h = 38.;
        if c.seen(c.row(h)) {
            c.p.text(c.at(20., h / 2.), Align2::LEFT_CENTER, "Font", sans(12.), dim());
            let current = self.selected_clip_index()
                .and_then(|k| self.timeline.clips[k].extra.get("text").and_then(|t| t["font"].as_str()).map(str::to_owned))
                .unwrap_or_else(crate::text::default_font);
            let idx = self.fonts_list.iter().position(|f| *f == current).unwrap_or(self.fonts_list.len().saturating_sub(1));
            let r = Rect::from_min_size(c.at(106., 7.), vec2(c.w - 122., 24.));
            dropdown(&c.p, r, &current);
            if let Some(res) = hit_in(ui, &*c, Id::new("font.dd"), r, Sense::click()) {
                if res.clicked() { self.popup = Some(Popup { target: PopupFor::Font, anchor: r, items: self.fonts_list.clone(), current: idx, fresh: true }); }
            }
        }
        c.y += h;
    }

    /// Bold / italic / underline on the left, alignment on the right.
    fn style_buttons(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        let h = 42.;
        if c.seen(c.row(h)) {
            for (i, (label, key)) in [("B", ins::TEXT_FLAGS[0]), ("I", ins::TEXT_FLAGS[1]), ("U", ins::TEXT_FLAGS[2])].into_iter().enumerate() {
                let r = Rect::from_min_size(c.at(16. + 34. * i as f32, 8.), vec2(30., 26.));
                let on = self.v(key, if ins::TEXT_FLAG_DEFAULTS[i] { 1. } else { 0. }) > 0.5;
                if let Some(res) = hit_in(ui, &*c, Id::new(("tstyle", key)), r, Sense::click()) {
                    if res.clicked() { self.vals.insert(key, if on { 0. } else { 1. }); self.shown = None; }
                }
                c.p.rect_filled(r, 7., if on { rgba(74, 125, 230, 190) } else { white(14) });
                c.p.rect_stroke(r, 7., Stroke::new(1.0_f32, white(if on { 70 } else { 30 })), StrokeKind::Inside);
                let font = match i { 0 => semibold(13.), _ => sans(13.) };
                let col = if on { Color32::WHITE } else { dim() };
                c.p.text(r.center(), Align2::CENTER_CENTER, label, font, col);
                if i == 2 { c.p.line_segment([r.center() + vec2(-4., 8.), r.center() + vec2(4., 8.)], Stroke::new(1.2_f32, col)); }
            }
            let align = self.v(ins::TEXT_ALIGN, 1.).round() as usize;
            for kind in 0..3usize {
                let r = Rect::from_min_size(c.at(c.w - 16. - 34. * (3 - kind) as f32 + 4., 8.), vec2(30., 26.));
                if let Some(res) = hit_in(ui, &*c, Id::new(("talign", kind)), r, Sense::click()) {
                    if res.clicked() { self.vals.insert(ins::TEXT_ALIGN, kind as f32); self.shown = None; }
                }
                let on = align == kind;
                c.p.rect_filled(r, 7., if on { rgba(74, 125, 230, 190) } else { white(14) });
                c.p.rect_stroke(r, 7., Stroke::new(1.0_f32, white(if on { 70 } else { 30 })), StrokeKind::Inside);
                align_icon(&c.p, r.center(), kind, if on { Color32::WHITE } else { dim() });
            }
        }
        c.y += h;
    }

    fn text_color(&mut self, ui: &mut egui::Ui, c: &mut Cur) {
        let rgb: Vec<f32> = ins::TEXT_RGB.iter().map(|p| p.val(&|k, d| self.v_dyn(k, d)).round()).collect();
        let col = Color32::from_rgb(rgb[0] as u8, rgb[1] as u8, rgb[2] as u8);
        let h = 44.;
        if c.seen(c.row(h)) {
            let sw = Rect::from_min_size(c.at(16., 8.), vec2(36., 28.));
            c.p.rect_filled(sw, 7., col);
            c.p.rect_stroke(sw, 7., Stroke::new(1.0_f32, white(60)), StrokeKind::Inside);
            let hex = format!("#{:02X}{:02X}{:02X}", rgb[0] as u8, rgb[1] as u8, rgb[2] as u8);
            let fr = Rect::from_min_size(c.at(62., 10.), vec2(96., 24.));
            if let Some(s) = self.num_field(ui, &*c, Id::new("text.hex"), fr, "", &hex, &hex) {
                if let Some(v) = parse_hex(&s) {
                    for (p, ch) in ins::TEXT_RGB.iter().zip(v) { self.vals.insert(p.key, p.norm(ch as f32)); }
                    self.shown = None;
                }
            }
            // quick swatches
            for (i, sc) in [(255u8, 255u8, 255u8), (20, 20, 24), (255, 214, 10), (255, 69, 58), (48, 209, 88), (10, 132, 255)].into_iter().enumerate() {
                let r = Rect::from_center_size(c.at(c.w - 16. - 10. - 22. * (5 - i) as f32 + 6., 22.), vec2(16., 16.));
                if let Some(res) = hit_in(ui, &*c, Id::new(("tswatch", i)), r, Sense::click()) {
                    if res.clicked() {
                        for (p, ch) in ins::TEXT_RGB.iter().zip([sc.0, sc.1, sc.2]) { self.vals.insert(p.key, p.norm(ch as f32)); }
                        self.shown = None;
                    }
                }
                c.p.circle_filled(r.center(), 7., Color32::from_rgb(sc.0, sc.1, sc.2));
                c.p.circle_stroke(r.center(), 7., Stroke::new(1.0_f32, white(60)));
            }
        }
        c.y += h;
        let tracks: Vec<[Color32; 2]> = (0..3).map(|k| {
            let (mut a, mut b) = ([rgb[0] as u8, rgb[1] as u8, rgb[2] as u8], [rgb[0] as u8, rgb[1] as u8, rgb[2] as u8]);
            a[k] = 0; b[k] = 255;
            [Color32::from_rgb(a[0], a[1], a[2]), Color32::from_rgb(b[0], b[1], b[2])]
        }).collect();
        for (k, p) in ins::TEXT_RGB.iter().enumerate() { self.srow(ui, c, p, Some(&tracks[k][..]), None); }
    }
}
