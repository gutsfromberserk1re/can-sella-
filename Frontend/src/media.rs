// Real media: import, background decoding (Stella's decoder) and the timeline (Stella's timeline-core).
use super::*;
use crate::decoder::{DecodedFrame, DecoderPool};
use pluto_timeline_core::{Clip, TrackId};
use std::sync::mpsc::{channel, Receiver, Sender};

pub const WAVEFORM_HZ: f64 = 40.0;
const FILMSTRIP_COUNT: usize = 10;

pub struct Media {
    pub path: String,
    pub name: String,
    pub duration: f64,
    pub thumb: Option<egui::TextureHandle>,
    pub thumbs: Vec<(f64, egui::TextureHandle)>,
    pub waveform: Option<Vec<f32>>,
    /// The file has a sound track.
    pub has_audio: bool,
}

/// A composited preview frame: CPU pixels (readback), or a native GL texture shared with the UI.
pub enum Frame {
    Pixels(u32, u32, Vec<u8>),
    Shared(crate::gpu::SharedGlPreviewFrame),
}

/// Compose: timeline snapshot, timeline seconds, output size.
pub enum Job {
    Thumb(String),
    Filmstrip(String, f64),
    Waveform(String),
    Compose(std::sync::Arc<crate::compose::Snapshot>, f64, u32, u32),
    /// Render the Effects tab's sample pictures.
    FxThumbs,
    /// Analyse the picture of clip (id, path, source time) for the Auto buttons.
    Analyze(String, String, f64, crate::auto::Which),
}

pub enum Done {
    Thumb(String, Result<DecodedFrame, String>),
    Filmstrip(String, Vec<(f64, DecodedFrame)>),
    Waveform(String, Vec<f32>),
    Composed(Result<Frame, String>),
    FxThumbs(Vec<(&'static str, u32, u32, Vec<u8>)>),
    Analysis(String, crate::auto::Which, Result<Vec<(&'static str, f32)>, String>),
}

/// Playback resolution (lines) and frame rate choices, as in Stella's preview dropdowns.
pub const PREVIEW_RES: [u32; 4] = [240, 480, 720, 1080];
pub const PREVIEW_FPS: [u32; 3] = [24, 30, 60];

/// 16:9 preview canvas for a resolution (even width so the encoder-style math stays exact).
pub fn preview_size(res: u32) -> (u32, u32) { ((res * 16 / 9) & !1, res) }

pub fn is_still(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".bmp", ".tga", ".webp"].iter().any(|e| p.ends_with(e))
}

pub fn is_audio(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    [".mp3", ".wav", ".aac", ".m4a", ".ogg", ".flac"].iter().any(|e| p.ends_with(e))
}

fn extract_waveform(path: &str) -> Vec<f32> {
    if is_still(path) { return Vec::new(); }
    ffmpeg_next::init().ok();
    let Ok(mut ictx) = ffmpeg_next::format::input(path) else { return Vec::new(); };
    let Some(stream) = ictx.streams().best(ffmpeg_next::media::Type::Audio) else { return Vec::new(); };
    let stream_idx = stream.index();
    let tb = f64::from(stream.time_base());
    let Ok(ctx) = ffmpeg_next::codec::context::Context::from_parameters(stream.parameters()) else { return Vec::new(); };
    let Ok(mut decoder) = ctx.decoder().audio() else { return Vec::new(); };

    let mut peaks: Vec<f32> = Vec::new();
    let mut sample_cursor: usize = 0;

    let mut process_frame = |frame: &ffmpeg_next::frame::Audio| {
        use ffmpeg_next::format::{sample::Type, Sample};
        let samples = frame.samples();
        let channels = frame.channels().max(1) as usize;
        let rate = frame.rate().max(1) as f64;
        if samples == 0 { return; }
        let start_sec = frame.pts()
            .map(|pts| (pts as f64 * tb).max(0.0))
            .unwrap_or_else(|| sample_cursor as f64 / rate);
        sample_cursor += samples;

        let fmt = frame.format();
        let planes = frame.planes();
        let amp_at = |s: usize| -> f32 {
            let mut peak = 0.0f32;
            match fmt {
                Sample::F32(Type::Planar) => {
                    for ch in 0..channels.min(planes) {
                        let d = frame.data(ch);
                        if let Some(b) = d.get(s * 4..s * 4 + 4) {
                            peak = peak.max(f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs());
                        }
                    }
                }
                Sample::F32(Type::Packed) => {
                    let d = frame.data(0);
                    for ch in 0..channels {
                        let o = (s * channels + ch) * 4;
                        if let Some(b) = d.get(o..o + 4) {
                            peak = peak.max(f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs());
                        }
                    }
                }
                Sample::I16(Type::Planar) => {
                    for ch in 0..channels.min(planes) {
                        let d = frame.data(ch);
                        if let Some(b) = d.get(s * 2..s * 2 + 2) {
                            peak = peak.max((i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).abs());
                        }
                    }
                }
                Sample::I16(Type::Packed) => {
                    let d = frame.data(0);
                    for ch in 0..channels {
                        let o = (s * channels + ch) * 2;
                        if let Some(b) = d.get(o..o + 2) {
                            peak = peak.max((i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).abs());
                        }
                    }
                }
                Sample::I32(Type::Planar) => {
                    for ch in 0..channels.min(planes) {
                        let d = frame.data(ch);
                        if let Some(b) = d.get(s * 4..s * 4 + 4) {
                            peak = peak.max((i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2147483648.0).abs());
                        }
                    }
                }
                Sample::I32(Type::Packed) => {
                    let d = frame.data(0);
                    for ch in 0..channels {
                        let o = (s * channels + ch) * 4;
                        if let Some(b) = d.get(o..o + 4) {
                            peak = peak.max((i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2147483648.0).abs());
                        }
                    }
                }
                Sample::U8(Type::Planar) => {
                    for ch in 0..channels.min(planes) {
                        if let Some(&b) = frame.data(ch).get(s) {
                            peak = peak.max(((b as f32 - 128.0) / 128.0).abs());
                        }
                    }
                }
                Sample::U8(Type::Packed) => {
                    let d = frame.data(0);
                    for ch in 0..channels {
                        if let Some(&b) = d.get(s * channels + ch) {
                            peak = peak.max(((b as f32 - 128.0) / 128.0).abs());
                        }
                    }
                }
                Sample::F64(Type::Planar) => {
                    for ch in 0..channels.min(planes) {
                        let d = frame.data(ch);
                        if let Some(b) = d.get(s * 8..s * 8 + 8) {
                            let v = f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32;
                            peak = peak.max(v.abs());
                        }
                    }
                }
                Sample::F64(Type::Packed) => {
                    let d = frame.data(0);
                    for ch in 0..channels {
                        let o = (s * channels + ch) * 8;
                        if let Some(b) = d.get(o..o + 8) {
                            let v = f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32;
                            peak = peak.max(v.abs());
                        }
                    }
                }
                _ => {}
            }
            peak.clamp(0.0, 1.0)
        };

        for s in 0..samples {
            let t = start_sec + s as f64 / rate;
            let bucket = (t * WAVEFORM_HZ).floor().max(0.0) as usize;
            if bucket >= peaks.len() { peaks.resize(bucket + 1, 0.0); }
            let a = amp_at(s);
            if a > peaks[bucket] { peaks[bucket] = a; }
        }
    };

    let mut decoded = ffmpeg_next::frame::Audio::empty();
    for (stream, packet) in ictx.packets() {
        if stream.index() != stream_idx { continue; }
        if decoder.send_packet(&packet).is_ok() {
            while decoder.receive_frame(&mut decoded).is_ok() {
                process_frame(&decoded);
            }
        }
    }
    let _ = decoder.send_eof();
    while decoder.receive_frame(&mut decoded).is_ok() {
        process_frame(&decoded);
    }
    peaks
}

pub fn worker(ctx: egui::Context) -> (Sender<Job>, Receiver<Done>) {
    let (tx, jobs) = channel::<Job>();
    let (out, rx) = channel::<Done>();
    std::thread::spawn(move || {
        let mut pool = DecoderPool::with_cache_budget(192 * 1024 * 1024);
        for job in jobs {
            let done = match job {
                Job::Thumb(path) => {
                    let f = if is_still(&path) { pool.still_frame(&path, 256) } else if is_audio(&path) { Err("Audio".into()) } else { pool.frame_at("thumb", &path, 0., 256, false) };
                    Done::Thumb(path, f)
                }
                Job::Filmstrip(path, duration) => {
                    let mut strip = Vec::new();
                    if !is_still(&path) && !is_audio(&path) && duration > 0.0 {
                        for k in 0..FILMSTRIP_COUNT {
                            let t = duration * (k as f64 + 0.5) / FILMSTRIP_COUNT as f64;
                            if let Ok(f) = pool.frame_at("strip", &path, t, 160, false) {
                                strip.push((t, f));
                            }
                        }
                    }
                    Done::Filmstrip(path, strip)
                }
                Job::Waveform(path) => Done::Waveform(path.clone(), extract_waveform(&path)),
                Job::Compose(snap, at, w, h) => Done::Composed(compose_preview(&snap, &mut pool, at, w, h)),
                Job::FxThumbs => Done::FxThumbs(crate::fxtab::render_thumbs()),
                Job::Analyze(id, path, t, which) => {
                    let frame = if is_still(&path) { pool.still_frame(&path, 480) } else { pool.frame_at("analyze", &path, t, 480, false) };
                    Done::Analysis(id, which, frame.map(|f| crate::auto::analyse(&f.rgba, which)))
                }
            };
            if out.send(done).is_err() { break; }
            ctx.request_repaint();
        }
    });
    (tx, rx)
}

/// Zero-copy GL texture when the WGL share group formed; otherwise (or on any error) the same
/// compositor with CPU readback.
fn compose_preview(snap: &crate::compose::Snapshot, pool: &mut DecoderPool, at: f64, w: u32, h: u32) -> Result<Frame, String> {
    use crate::gpu::GpuPreviewRenderer;
    if GpuPreviewRenderer::shared_gl_available() {
        match crate::compose::render_frame_shared(snap, pool, at, w, h) {
            Ok(frame) => return Ok(Frame::Shared(frame)),
            Err(e) => {
                crate::gpu::report_shared_gl_fallback(&format!("Stella shared preview failed ({e}); using readback"));
                GpuPreviewRenderer::disable_shared_gl();
                crate::shared_preview::restore_host_gl();
            }
        }
    }
    crate::compose::render_frame(snap, pool, at, w, h, false).map(|(pixels, _)| Frame::Pixels(w, h, pixels))
}

fn texture(ctx: &egui::Context, name: &str, f: &DecodedFrame) -> egui::TextureHandle {
    let img = egui::ColorImage::from_rgba_unmultiplied([f.width as usize, f.height as usize], &f.rgba);
    ctx.load_texture(name, img, egui::TextureOptions::LINEAR)
}

/// Draws a texture inside `r`, keeping its aspect ratio.
pub fn fit(p: &egui::Painter, t: &egui::TextureHandle, r: Rect) {
    let s = t.size_vec2();
    let k = (r.width() / s.x).min(r.height() / s.y);
    p.image(t.id(), Rect::from_center_size(r.center(), s * k), Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)), Color32::WHITE);
}

/// Draws a texture filling `r` (cover/crop to aspect).
pub fn fill(p: &egui::Painter, t: &egui::TextureHandle, r: Rect) {
    let s = t.size_vec2();
    if s.x <= 0. || s.y <= 0. || r.width() <= 0. || r.height() <= 0. { return; }
    let ar = r.width() / r.height();
    let tar = s.x / s.y;
    let uv = if tar > ar {
        let keep = ar / tar;
        let pad = (1. - keep) * 0.5;
        Rect::from_min_max(pos2(pad, 0.), pos2(1. - pad, 1.))
    } else {
        let keep = tar / ar;
        let pad = (1. - keep) * 0.5;
        Rect::from_min_max(pos2(0., pad), pos2(1., 1. - pad))
    };
    p.image(t.id(), r, uv, Color32::WHITE);
}

/// Draws real audio waveform peaks inside `r`.
pub fn draw_waveform(p: &egui::Painter, r: Rect, peaks: &[f32], offset: f64, duration: f64, col: Color32, centered: bool) {
    if peaks.is_empty() || r.width() <= 2. || r.height() <= 2. || duration <= 0. { return; }
    let step = 3.0f32;
    let bars = (r.width() / step).floor().max(1.) as usize;
    let i0 = (offset * WAVEFORM_HZ).max(0.);
    let span = (duration * WAVEFORM_HZ).max(1.);
    for b in 0..bars {
        let a = (i0 + span * (b as f64 / bars as f64)).floor() as usize;
        let z = (i0 + span * ((b + 1) as f64 / bars as f64)).ceil() as usize;
        let a = a.min(peaks.len().saturating_sub(1));
        let z = z.max(a + 1).min(peaks.len());
        let amp = peaks[a..z].iter().copied().fold(0.0f32, f32::max).clamp(0., 1.).powf(0.7);
        let x = r.left() + (b as f32 + 0.5) * step;
        if centered {
            let hh = (amp * r.height() * 0.44).max(1.);
            p.line_segment([pos2(x, r.center().y - hh), pos2(x, r.center().y + hh)], Stroke::new(1.5_f32, col));
        } else {
            let h = (amp * r.height() * 0.88).max(1.);
            p.line_segment([pos2(x, r.bottom() - 1.), pos2(x, r.bottom() - 1. - h)], Stroke::new(1.5_f32, col));
        }
    }
}

pub const MEDIA_EXTENSIONS: &[&str] = &["mp4", "mov", "mkv", "webm", "avi", "mp3", "wav", "aac", "m4a", "ogg", "flac", "png", "jpg", "jpeg", "bmp", "tga", "webp"];

impl Editor {
    /// Timeline length shown in seconds (at least 30).
    pub fn length(&self) -> f32 { self.timeline.clips.iter().map(|c| c.end()).fold(30., f64::max) as f32 }

    pub fn end_of_clips(&self) -> f32 { self.timeline.clips.iter().map(|c| c.end()).fold(0., f64::max) as f32 }

    pub fn import(&mut self) {
        let Some(files) = rfd::FileDialog::new()
            .add_filter("Media", MEDIA_EXTENSIONS)
            .pick_files() else { return };
        self.import_paths(files);
    }

    /// Adds files to the library (from the dialog, a drop on the window or the command line).
    pub fn import_paths(&mut self, files: Vec<std::path::PathBuf>) {
        for file in files {
            let path = file.to_string_lossy().into_owned();
            let supported = file.extension().and_then(|e| e.to_str()).is_some_and(|e| MEDIA_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
            if !supported { self.status = format!("{path} is not a media file Stella can open"); continue; }
            if self.library.iter().any(|m| m.path == path) { continue; }
            let mut has_audio = is_audio(&path);
            let duration = if is_still(&path) { 5. } else {
                ffmpeg_next::init().ok();
                match ffmpeg_next::format::input(&path) {
                    Ok(i) if i.duration() > 0 => {
                        has_audio = has_audio || i.streams().best(ffmpeg_next::media::Type::Audio).is_some();
                        i.duration() as f64 / 1_000_000.
                    }
                    _ => { self.status = format!("Could not read {path}"); continue; }
                }
            };
            let name = file.file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
            if let Some(w) = &self.jobs {
                if !is_audio(&path) { w.send(Job::Thumb(path.clone())).ok(); }
                if !is_still(&path) && !is_audio(&path) { w.send(Job::Filmstrip(path.clone(), duration)).ok(); }
                if !is_still(&path) { w.send(Job::Waveform(path.clone())).ok(); }
            }
            self.library.push(Media { path, name, duration, thumb: None, thumbs: Vec::new(), waveform: None, has_audio });
        }
    }

    /// Appends a library item to the end of V1 (or A1 for audio-only files).
    pub fn add_to_timeline(&mut self, i: usize) {
        let Some(m) = self.library.get(i) else { return };
        let track = if is_audio(&m.path) { TrackId::A1 } else { TrackId::V1 };
        if self.lane_locked[track.sort_index().min(11)] { self.status = "That track is locked".into(); return; }
        self.next_id += 1;
        let mut clip = Clip {
            id: format!("clip{}", self.next_id), track, start: self.end_of_clips() as f64,
            duration: m.duration, label: m.name.clone(), linked_clip_id: None, extra: Default::default(),
        };
        clip.extra.insert("path".into(), m.path.clone().into());
        clip.extra.insert("sourceDuration".into(), m.duration.into());
        if let Err(e) = self.timeline.add_clip(clip) { self.status = format!("{e:?}"); }
    }

    /// Starts the analysis behind an "Auto" button, if one was pressed.
    fn start_auto(&mut self) {
        let which = match std::mem::take(&mut self.auto_pending) { 1 => crate::auto::Which::Light, 2 => crate::auto::Which::Color, _ => return };
        let Some(c) = self.selected.as_ref().and_then(|id| self.timeline.clips.iter().find(|c| &c.id == id)) else { return };
        let Some(path) = c.extra.get("path").and_then(|v| v.as_str()).filter(|p| !p.is_empty()) else { self.status = "Auto needs a picture clip".into(); return };
        let t = crate::edit::offset(c) + (self.head as f64 - c.start).clamp(0., c.duration);
        if let Some(w) = &self.jobs { w.send(Job::Analyze(c.id.clone(), path.to_owned(), t, which)).ok(); self.status = "Analysing\u{2026}".into(); }
    }

    /// Collects finished renders and asks for the frame under the playhead.
    pub fn pump(&mut self, ctx: &egui::Context, gl: Option<&eframe::glow::Context>) {
        if let Some(gl) = gl { self.shared.after_draw(gl); }
        while let Some(done) = self.done.as_ref().and_then(|r| r.try_recv().ok()) {
            match done {
                Done::Thumb(path, Ok(f)) => {
                    if let Some(m) = self.library.iter_mut().find(|m| m.path == path) { m.thumb = Some(texture(ctx, &path, &f)); }
                }
                Done::Filmstrip(path, frames) => {
                    if let Some(m) = self.library.iter_mut().find(|m| m.path == path) {
                        m.thumbs = frames.into_iter().enumerate()
                            .map(|(k, (t, f))| (t, texture(ctx, &format!("{path}#strip{k}"), &f)))
                            .collect();
                    }
                }
                Done::Waveform(path, peaks) => {
                    if let Some(m) = self.library.iter_mut().find(|m| m.path == path) {
                        m.waveform = Some(peaks);
                    }
                }
                Done::Composed(Ok(Frame::Pixels(w, h, pixels))) => {
                    let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &pixels);
                    self.shared.clear();
                    self.preview = Some(ctx.load_texture("preview", img, egui::TextureOptions::LINEAR));
                    self.busy = false;
                }
                Done::Composed(Ok(Frame::Shared(frame))) => {
                    self.busy = false;
                    match gl {
                        Some(gl) if self.shared.show(gl, frame) => self.preview = None,
                        _ => {
                            // Could not take the texture: give it back and re-render through readback.
                            if gl.is_some() { crate::shared_preview::Shared::discard(frame); }
                            crate::gpu::GpuPreviewRenderer::disable_shared_gl();
                            self.shown = None;
                        }
                    }
                }
                Done::Composed(Err(e)) => { self.status = e; self.busy = false; }
                Done::FxThumbs(list) => {
                    for (id, w, h, px) in list {
                        let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px);
                        self.fx_thumbs.insert(id, ctx.load_texture(format!("fx-{id}"), img, egui::TextureOptions::LINEAR));
                    }
                }
                Done::Analysis(id, which, result) => match result {
                    Ok(values) if values.is_empty() => self.status = "Nothing to analyse in this picture".into(),
                    Ok(values) => {
                        if self.selected.as_deref() == Some(id.as_str()) {
                            for (k, v) in values { self.vals.insert(k, v); }
                            self.shown = None;
                            self.status = match which { crate::auto::Which::Light => "Light adjusted".into(), crate::auto::Which::Color => "White balance adjusted".into() };
                        }
                    }
                    Err(e) => self.status = format!("Auto failed: {e}"),
                },
                Done::Thumb(_, Err(e)) => { if e != "Audio" { self.status = e; } }
            }
        }
        let fps = self.preview_fps.max(1) as f64;
        let t = (self.head as f64 * fps + 1e-4).floor() / fps;
        self.start_auto();
        let snap = self.snapshot();
        if !crate::compose::has_picture(&snap, t) { self.preview = None; self.shared.clear(); self.shown = None; return; }
        // one request in flight; the newest position/edit/resolution is picked up when it returns
        let key = ((t * fps).round() as i64, snap.sig ^ (self.preview_res as u64) << 40 ^ (self.preview_fps as u64) << 52);
        if !self.busy && self.shown != Some(key) {
            let (w, h) = preview_size(self.preview_res);
            if let Some(worker) = &self.jobs { self.busy = worker.send(Job::Compose(snap, t, w, h)).is_ok(); }
            self.shown = Some(key);
        }
    }
}
