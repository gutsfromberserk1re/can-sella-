// Clip editing, per-clip look (transform + colour + keyframes), transitions and export.
use super::*;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::Stdio;
use pluto_timeline_core::Clip;
use std::collections::HashMap;
use serde_json::json;
use crate::compose::{self, Snapshot};

/// Inspector values stored per clip (the inspector itself shows the selected clip's).
/// Keyframe tracks stored per clip.
const KEYS: [&str; 7] = ["kf.x", "kf.y", "kf.scale", "kf.rot", "kf.op", "kf.crop", "kf.distort"];

/// Keyframes of one clip: track -> (keys, easing preset).
pub type KeyData = HashMap<&'static str, (Vec<(f32, f32)>, usize)>;

pub enum ExportMsg { Progress(String), Done(String) }

/// Source in-point of a clip, in timeline-core's `sourceOffset` key (older "offset" is still read).
pub fn offset(c: &Clip) -> f64 { c.extra.get("sourceOffset").or_else(|| c.extra.get("offset")).and_then(|v| v.as_f64()).unwrap_or(0.) }

/// A clip drag in progress. The clips are moved on screen while dragging; the edit itself is
/// handed to timeline-core (move_clip / trim_clip, Stella's rules) when the mouse is released.
pub struct DragState {
    pub id: String,
    pub part: i8,            // -1 left edge, 0 body, 1 right edge
    pub orig: Vec<Clip>,     // the clip and its linked partner as they were before the drag
    pub acc: f64,            // pointer travel in seconds
    pub raw_start: f64,      // unsnapped desired start (what core receives)
    pub start: f64,
    pub end: f64,
    pub track: pluto_timeline_core::TrackId,
    pub snapped: bool,
}

impl Editor {
    /// The inspector shows the selected clip's values; swap them when the selection changes.
    pub fn sync_look(&mut self) {
        if self.active == self.selected { return; }
        if let Some(old) = self.active.take() {
            let saved = compose::look_keys().into_iter().filter_map(|k| Some((k, *self.vals.get(k)?))).collect();
            self.looks.insert(old.clone(), saved);
            let keys = self.take_keys();
            self.clip_keys.insert(old, keys);
        }
        for k in compose::look_keys() { self.vals.remove(k); }
        self.take_keys();
        if let Some(id) = self.selected.clone() {
            if let Some(saved) = self.looks.get(&id) { self.vals.extend(saved.iter().map(|(k, v)| (*k, *v))); }
            for (k, (keys, preset)) in self.clip_keys.get(&id).cloned().unwrap_or_default() {
                self.keys.insert(k, keys);
                self.preset_of.insert(k, preset);
            }
        }
        self.active = self.selected.clone();
    }

    /// Removes the inspector's keyframe tracks and returns them.
    fn take_keys(&mut self) -> KeyData {
        let mut out = KeyData::new();
        for k in KEYS {
            let keys = self.keys.remove(k);
            let preset = self.preset_of.remove(k).unwrap_or(0);
            if let Some(keys) = keys.filter(|v| !v.is_empty()) { out.insert(k, (keys, preset)); }
        }
        out
    }

    /// Detached copy of everything the compositor needs for the current edit.
    pub fn snapshot(&self) -> Snapshot {
        let (mut props, mut frames) = (BTreeMap::new(), BTreeMap::new());
        for c in &self.timeline.clips {
            let live = self.active.as_deref() == Some(c.id.as_str());
            let saved = self.looks.get(&c.id);
            let get = |k: &str, d: f32| -> f32 { *(if live { self.vals.get(k) } else { saved.and_then(|m| m.get(k)) }).unwrap_or(&d) };
            props.insert(c.id.clone(), compose::props_from_vals(&get));
            let tracks: Vec<(&str, Vec<(f32, f32)>, usize)> = if live {
                KEYS.iter().filter_map(|k| Some((*k, self.keys.get(k)?.clone(), *self.preset_of.get(k).unwrap_or(&0)))).collect()
            } else {
                self.clip_keys.get(&c.id).map(|m| m.iter().map(|(k, (v, p))| (*k, v.clone(), *p)).collect()).unwrap_or_default()
            };
            let tracks: Vec<compose::KeyTrack> = tracks.iter().map(|(k, v, p)| (*k, v.as_slice(), *p)).collect();
            frames.insert(c.id.clone(), compose::keyframes_from_tracks(&tracks));
        }
        Snapshot::new(self.timeline.clips.clone(), props, frames)
    }

    /// T cycles the transition on the selected clip's outgoing edge; Shift+T clears it.
    pub fn cycle_transition(&mut self, clear: bool) {
        let Some(id) = self.selected.clone() else { self.status = "Select a clip first".into(); return };
        let Some(i) = self.timeline.clips.iter().position(|c| c.id == id) else { return };
        let current = self.timeline.clips[i].extra.get("transitionOut").and_then(|t| t["type"].as_str())
            .and_then(|s| compose::TRANSITIONS.iter().position(|t| *t == s));
        let next = if clear { None } else { match current { None => Some(0), Some(n) if n + 1 < compose::TRANSITIONS.len() => Some(n + 1), _ => None } };
        match next {
            Some(n) => {
                let kind = compose::TRANSITIONS[n];
                self.timeline.clips[i].extra.insert("transitionOut".into(), json!({ "type": kind, "duration": 1.0 }));
                let joined = compose::next_on_track(&self.timeline.clips, &self.timeline.clips[i]).is_some();
                self.status = if joined { format!("Transition: {kind}") } else { format!("Transition: {kind} (needs a clip right after)") };
            }
            None => { self.timeline.clips[i].extra.remove("transitionOut"); self.status = "Transition removed".into(); }
        }
    }

    /// Detaches a video clip's audio onto A1 as a linked audio clip.
    pub fn detach_audio(&mut self, id: &str) {
        let Some(i) = self.timeline.clips.iter().position(|c| c.id == id) else { return };
        if !self.timeline.clips[i].track.is_video() { return; }
        if self.timeline.clips[i].extra.get("audioDetached").and_then(|v| v.as_bool()).unwrap_or(false) { return; }
        let path = self.timeline.clips[i].extra.get("path").and_then(|v| v.as_str()).unwrap_or_default().to_owned();
        if path.is_empty() || media::is_still(&path) { return; }
        self.next_id += 1;
        let audio_id = format!("clip{}", self.next_id);
        let mut extra = self.timeline.clips[i].extra.clone();
        extra.remove("transitionOut");
        extra.remove("audioDetached");
        let audio_clip = Clip {
            id: audio_id.clone(),
            track: pluto_timeline_core::TrackId::A1,
            start: self.timeline.clips[i].start,
            duration: self.timeline.clips[i].duration,
            label: self.timeline.clips[i].label.clone(),
            linked_clip_id: Some(id.to_owned()),
            extra,
        };
        if let Err(e) = self.timeline.add_clip(audio_clip) {
            self.status = format!("Could not detach audio: {e:?}");
            return;
        }
        self.timeline.clips[i].linked_clip_id = Some(audio_id);
        self.timeline.clips[i].extra.insert("audioDetached".into(), json!(true));
        self.status = "Audio detached to A1 (linked)".into();
    }

    /// Separates a linked video/audio pair so they move and edit independently.
    pub fn separate_audio(&mut self, id: &str) {
        let Some(partner) = self.timeline.clips.iter().find(|c| c.id == id).and_then(|c| c.linked_clip_id.clone()) else { return };
        for c in &mut self.timeline.clips {
            if c.id == id || c.id == partner {
                c.linked_clip_id = None;
            }
        }
        self.status = "Audio separated".into();
    }

    pub fn split(&mut self, id: &str, at: f64) {
        self.sync_look();
        let partner = self.timeline.clips.iter().find(|c| c.id == id).and_then(|c| c.linked_clip_id.clone());
        self.next_id += 1;
        let right_id = format!("clip{}", self.next_id);
        match self.timeline.split_clip(id, at, right_id.clone()) {
            Ok(_) => {
                self.copy_look(id, &right_id);
                if let Some(p) = &partner { self.copy_look(p, &format!("{right_id}-linked")); }
                // the first half no longer carries the outgoing transition
                for cid in std::iter::once(id.to_owned()).chain(partner) {
                    if let Some(c) = self.timeline.clips.iter_mut().find(|c| c.id == cid) { c.extra.remove("transitionOut"); }
                }
                self.shown = None;
            }
            Err(e) => self.status = format!("Cannot split there: {e:?}"),
        }
    }

    /// Gives `dst` the inspector values and keyframes of `src`.
    fn copy_look(&mut self, src: &str, dst: &str) {
        let live = self.active.as_deref() == Some(src);
        let saved: HashMap<&'static str, f32> = if live {
            compose::look_keys().into_iter().filter_map(|k| Some((k, *self.vals.get(k)?))).collect()
        } else { self.looks.get(src).cloned().unwrap_or_default() };
        self.looks.insert(dst.to_owned(), saved);
        let keys: KeyData = if live {
            KEYS.iter().filter_map(|k| Some((*k, (self.keys.get(k)?.clone(), *self.preset_of.get(k).unwrap_or(&0))))).collect()
        } else { self.clip_keys.get(src).cloned().unwrap_or_default() };
        self.clip_keys.insert(dst.to_owned(), keys);
    }

    pub fn delete_selected(&mut self) {
        let Some(id) = self.selected.take() else { return };
        match self.timeline.delete_clip(&id) {
            Ok(removed) => {
                for c in removed { self.looks.remove(&c.id); self.clip_keys.remove(&c.id); }
                self.active = None;
                self.shown = None;
            }
            Err(e) => self.status = format!("Cannot delete: {e:?}"),
        }
    }

    // ---- dragging ---------------------------------------------------------------------

    /// Snap threshold in seconds, zoom aware (Stella: 13 px, clamped to 0.18..0.75 s).
    pub fn snap_threshold(&self) -> f64 { (13. / self.pps.max(1.) as f64).clamp(0.18, 0.75) }

    pub fn begin_drag(&mut self, id: &str, part: i8) {
        let Some(clip) = self.timeline.clips.iter().find(|c| c.id == id).cloned() else { return };
        let mut orig = vec![clip.clone()];
        if let Some(p) = clip.linked_clip_id.as_deref().and_then(|pid| self.timeline.clips.iter().find(|c| c.id == pid)) { orig.push(p.clone()); }
        self.drag_state = Some(DragState {
            id: id.to_owned(), part, acc: 0., raw_start: clip.start, start: clip.start, end: clip.end(), track: clip.track, orig, snapped: false,
        });
    }

    /// Stella's TimelineSnapStart: pull the clip's start or end onto another lane's clip edge or the playhead.
    fn snap_start(&self, start: f64, duration: f64, track: pluto_timeline_core::TrackId, moving: &[String]) -> (f64, bool) {
        if !self.snap { return (start.max(0.), false); }
        let threshold = self.snap_threshold();
        let (mut best, mut snapped, mut hit) = (threshold, start.max(0.), false);
        let mut points: Vec<f64> = vec![self.head as f64];
        for c in &self.timeline.clips {
            if moving.contains(&c.id) || c.track == track { continue; }
            points.push(c.start);
            points.push(c.end());
        }
        for p in points {
            for value in [p, p - duration] {
                let d = (value - start).abs();
                if d < best { best = d; snapped = value.max(0.); hit = true; }
            }
        }
        (snapped, hit)
    }

    /// Moves the dragged clip(s) on screen. `target` is the lane under the pointer (same media kind only).
    pub fn update_drag(&mut self, dx: f64, target: Option<pluto_timeline_core::TrackId>) {
        let Some(mut st) = self.drag_state.take() else { return };
        st.acc += dx;
        let main = st.orig[0].clone();
        let hold_frame = media::is_still(main.extra.get("path").and_then(|v| v.as_str()).unwrap_or_default());
        let (o_start, o_end, o_off) = (main.start, main.end(), offset(&main));
        let moving: Vec<String> = st.orig.iter().map(|c| c.id.clone()).collect();
        let group = main.extra.get("groupId").and_then(|v| v.as_str()).map(str::to_owned);
        let others = |s: &Self| -> Vec<(f64, f64)> {
            s.timeline.clips.iter()
                .filter(|c| !moving.contains(&c.id) && c.track == main.track)
                .filter(|c| group.is_none() || c.extra.get("groupId").and_then(|v| v.as_str()) != group.as_deref())
                .map(|c| (c.start, c.end())).collect()
        };
        match st.part {
            -1 => {
                let mut min_start = if hold_frame { 0. } else { (o_start - o_off).max(0.) };
                for (_, end) in others(self) { if end <= o_start + 0.001 && end > min_start { min_start = end; } }
                st.start = (o_start + st.acc).clamp(min_start, o_end - 0.05);
                st.end = o_end;
            }
            1 => {
                let source = self.source_duration(&main);
                let mut max_end = if hold_frame { 1.0e9 } else if source > 0. { o_start + (source - o_off).max(0.) } else { o_end + 3600. };
                for (start, _) in others(self) { if start >= o_end - 0.001 && start < max_end { max_end = start; } }
                st.start = o_start;
                st.end = (o_end + st.acc).clamp(o_start + 0.05, max_end.max(o_start + 0.05));
            }
            _ => {
                st.raw_start = (o_start + st.acc).max(0.);
                if let Some(t) = target.filter(|t| t.is_video() == main.track.is_video()) { st.track = t; }
                let (s, hit) = self.snap_start(st.raw_start, main.duration, st.track, &moving);
                st.start = s; st.end = s + main.duration; st.snapped = hit;
            }
        }
        // live preview of the pending edit
        for o in &st.orig {
            if let Some(c) = self.timeline.clips.iter_mut().find(|c| c.id == o.id) {
                match st.part {
                    0 => { c.start = (o.start + (st.start - main.start)).max(0.); if o.id == main.id { c.track = st.track; } }
                    -1 => {
                        let d = st.start - main.start;
                        c.start = o.start + d; c.duration = (o.duration - d).max(0.05);
                        c.extra.insert("sourceOffset".into(), (offset(o) + d).max(0.).into());
                    }
                    _ => c.duration = (st.end - o.start).max(0.05),
                }
            }
        }
        self.drag_state = Some(st);
        self.shown = None;
    }

    fn source_duration(&self, c: &Clip) -> f64 {
        let path = c.extra.get("path").and_then(|v| v.as_str());
        self.library.iter().find(|m| Some(m.path.as_str()) == path).map(|m| m.duration)
            .or_else(|| c.extra.get("sourceDuration").and_then(|v| v.as_f64())).unwrap_or(0.)
    }

    /// Mouse released: put the clips back and let timeline-core apply the edit (it enforces the rules).
    pub fn finish_drag(&mut self) {
        let Some(st) = self.drag_state.take() else { return };
        let main = st.orig[0].clone();
        for o in &st.orig {
            if let Some(c) = self.timeline.clips.iter_mut().find(|c| c.id == o.id) { *c = o.clone(); }
        }
        self.shown = None;
        let result = match st.part {
            0 => {
                if (st.raw_start - main.start).abs() <= 0.0005 && st.track == main.track { return; }
                let threshold = if self.snap { self.snap_threshold() } else { 0. };
                self.timeline.move_clip(&st.id, st.raw_start, st.track, self.head as f64, threshold).map(|_| ())
            }
            _ => {
                if (st.start - main.start).abs() <= 0.0005 && (st.end - main.end()).abs() <= 0.0005 { return; }
                let source = Some(self.source_duration(&main)).filter(|d| *d > 0.);
                self.timeline.trim_clip(&st.id, st.start, st.end, source).map(|_| ())
            }
        };
        if let Err(e) = result { self.status = format!("Edit not allowed there: {e:?}"); }
    }

    /// Renders the whole timeline (gaps are black) to a 1080p30 MP4. Every frame goes
    /// through the same GPU compositor as the preview; ffmpeg only encodes and mixes audio.
    pub fn export(&mut self, ctx: &egui::Context) {
        if self.exporting.is_some() { return; }
        if self.timeline.clips.is_empty() { self.status = "Nothing to export".into(); return; }
        let snap = self.snapshot();
        let total = self.end_of_clips() as f64;
        let Some(out) = rfd::FileDialog::new().add_filter("MP4", &["mp4"]).set_file_name("export.mp4").save_file() else { return };
        let local = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("ffmpeg").join("ffmpeg.exe")));
        let ffmpeg: std::path::PathBuf = local.filter(|p| p.exists()).unwrap_or_else(|| "ffmpeg".into());
        // (path, source offset, duration, timeline start) for every clip that has sound
        ffmpeg_next::init().ok();
        let mut audio = Vec::new();
        let mut order: Vec<&Clip> = snap.clips.iter().collect();
        order.sort_by(|a, b| a.start.total_cmp(&b.start));
        for c in order {
            if c.track.is_video() && c.extra.get("audioDetached").and_then(|v| v.as_bool()).unwrap_or(false) { continue; }
            let path = c.extra.get("path").and_then(|v| v.as_str()).unwrap_or_default();
            if media::is_still(path) { continue; }
            let has_audio = ffmpeg_next::format::input(&path).ok().is_some_and(|f| f.streams().best(ffmpeg_next::media::Type::Audio).is_some());
            if has_audio { audio.push((path.to_owned(), offset(c), c.duration, c.start)); }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let msg = run_export(&snap, &audio, total, &out, &ffmpeg, &tx, &ctx);
            tx.send(ExportMsg::Done(msg)).ok();
            ctx.request_repaint();
        });
        self.exporting = Some(rx);
        self.status = "Exporting\u{2026}".into();
    }
}

fn run_export(
    snap: &Snapshot, audio: &[(String, f64, f64, f64)], total: f64, out: &std::path::Path, ffmpeg: &std::path::Path,
    progress: &std::sync::mpsc::Sender<ExportMsg>, ctx: &egui::Context,
) -> String {
    const FPS: f64 = 30.;
    let frames = (total * FPS).ceil().max(1.) as u64;
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.args(["-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", "1920x1080", "-r", "30", "-i", "-"]);
    for (path, off, dur, _) in audio { cmd.args(["-ss", &off.to_string(), "-t", &dur.to_string(), "-i", path]); }
    if audio.is_empty() {
        cmd.args(["-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo", "-map", "0:v", "-map", "1:a"]);
    } else {
        let (mut filter, mut labels) = (String::new(), String::new());
        for (i, (_, _, dur, start)) in audio.iter().enumerate() {
            let (k, ms) = (i + 1, (start * 1000.).round() as i64);
            filter += &format!("[{k}:a]aresample=48000,aformat=channel_layouts=stereo,atrim=duration={dur},asetpts=N/SR/TB,adelay={ms}|{ms}[a{k}];");
            labels += &format!("[a{k}]");
        }
        filter += &format!("{labels}amix=inputs={}:normalize=0:duration=longest[aout]", audio.len());
        cmd.args(["-filter_complex", &filter, "-map", "0:v", "-map", "[aout]"]);
    }
    cmd.args(["-t", &total.to_string(), "-c:v", "libx264", "-crf", "20", "-pix_fmt", "yuv420p", "-c:a", "aac"]).arg(out);
    cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; cmd.creation_flags(0x0800_0000); } // no console window

    let mut child = match cmd.spawn() { Ok(c) => c, Err(e) => return format!("ffmpeg not found: {e}") };
    let (Some(mut stdin), Some(mut err)) = (child.stdin.take(), child.stderr.take()) else { return "Could not talk to ffmpeg".into() };
    let reader = std::thread::spawn(move || { let mut s = String::new(); err.read_to_string(&mut s).ok(); s });

    let mut pool = decoder::DecoderPool::with_cache_budget(256 * 1024 * 1024);
    let (mut skipped, mut failure) = (0usize, None);
    for i in 0..frames {
        match compose::render_frame(snap, &mut pool, i as f64 / FPS, 1920, 1080, true) {
            Ok((pixels, s)) => { skipped += s; if stdin.write_all(&pixels).is_err() { break; } } // ffmpeg stopped; its stderr says why
            Err(e) => { failure = Some(e); break; }
        }
        if i % 10 == 0 { progress.send(ExportMsg::Progress(format!("Exporting {}%", i * 100 / frames))).ok(); ctx.request_repaint(); }
    }
    drop(stdin);
    if failure.is_some() { child.kill().ok(); }
    let status = child.wait();
    let stderr = reader.join().unwrap_or_default();
    match (failure, status) {
        (Some(e), _) => format!("Export failed: {e}"),
        (None, Ok(s)) if s.success() && skipped > 0 => format!("Export finished ({skipped} layers skipped)"),
        (None, Ok(s)) if s.success() => "Export finished".into(),
        _ => format!("Export failed: {}", stderr.lines().last().unwrap_or("ffmpeg stopped")),
    }
}

impl Editor {
    pub fn shortcuts(&mut self, ctx: &egui::Context) {
        use egui::{Key, Modifiers};
        let hit = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        let none = Modifiers::NONE;

        if hit(Modifiers::COMMAND, Key::I) { self.import(); }
        if hit(Modifiers::COMMAND, Key::E) { self.export(ctx); }

        for (k, tool) in [(Key::V, 0), (Key::C, 1), (Key::P, 2), (Key::H, 3)] {
            if hit(none, k) { self.tool = tool; }
        }
        if hit(none, Key::Space) { self.playing = !self.playing; }
        if hit(none, Key::K) { self.playing = false; }
        if hit(none, Key::L) { self.playing = true; }

        // frame step, Shift for one second (Shift is checked first)
        for (k, dir) in [(Key::ArrowLeft, -1f32), (Key::ArrowRight, 1.)] {
            let step = if hit(Modifiers::SHIFT, k) { 1. } else if hit(none, k) { 1. / 30. } else { continue };
            self.head = (self.head + dir * step).clamp(0., self.length());
        }
        if hit(none, Key::Home) { self.head = 0.; }
        if hit(none, Key::End) { self.head = self.end_of_clips(); }

        // split the selected clip (or the one under the playhead)
        if hit(none, Key::S) {
            let t = self.head as f64;
            let under = |c: &&Clip| t > c.start && t < c.end();
            let id = self.timeline.clips.iter().filter(under).find(|c| Some(&c.id) == self.selected.as_ref())
                .or_else(|| self.timeline.clips.iter().find(under))
                .map(|c| c.id.clone());
            if let Some(id) = id { self.split(&id, t); }
        }
        if hit(Modifiers::SHIFT, Key::T) { self.cycle_transition(true); }
        else if hit(none, Key::T) { self.cycle_transition(false); }
        if hit(none, Key::Delete) || hit(none, Key::Backspace) { self.delete_selected(); }
        if hit(none, Key::N) { self.snap = !self.snap; self.status = if self.snap { "Snapping on".into() } else { "Snapping off".into() }; }

        if hit(none, Key::Equals) || hit(none, Key::Plus) { self.zoom = (self.zoom * 1.4).min(40.); }
        if hit(none, Key::Minus) { self.zoom = (self.zoom / 1.4).max(1.); }
        if hit(none, Key::Backslash) { self.zoom = 1.; self.pan = 0.; }
    }
}
