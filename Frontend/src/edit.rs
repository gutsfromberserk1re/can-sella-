// Clip editing, per-clip look (transform + colour + keyframes), transitions and export.
use super::*;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::Stdio;
use pluto_timeline_core::Clip;
use serde_json::json;
use crate::compose::{self, Snapshot};

/// Inspector values stored per clip (the inspector itself shows the selected clip's).
const LOOK: [&str; 15] = ["t.scale", "t.rot", "t.op", "t.x", "t.y", "c.exp", "c.con", "c.bri", "c.hi", "c.blk", "c.sh", "c.temp", "c.tint", "c.sat", "c.vib"];
/// Keyframe tracks stored per clip.
const KEYS: [&str; 7] = ["kf.x", "kf.y", "kf.scale", "kf.rot", "kf.op", "kf.crop", "kf.distort"];

/// Keyframes of one clip: track -> (keys, easing preset).
pub type KeyData = HashMap<&'static str, (Vec<(f32, f32)>, usize)>;

pub enum ExportMsg { Progress(String), Done(String) }

pub fn offset(c: &Clip) -> f64 { c.extra.get("offset").and_then(|v| v.as_f64()).unwrap_or(0.) }

impl Editor {
    /// The inspector shows the selected clip's values; swap them when the selection changes.
    pub fn sync_look(&mut self) {
        if self.active == self.selected { return; }
        if let Some(old) = self.active.take() {
            let saved = LOOK.iter().filter_map(|k| Some((*k, *self.vals.get(k)?))).collect();
            self.looks.insert(old.clone(), saved);
            let keys = self.take_keys();
            self.clip_keys.insert(old, keys);
        }
        for k in LOOK { self.vals.remove(k); }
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
        let partner = self.timeline.clips.iter().find(|c| c.id == id).and_then(|c| c.linked_clip_id.clone());
        let new_main = self.split_one(id, at);
        if let Some(pid) = partner {
            let new_partner = self.split_one(&pid, at);
            if let (Some(a), Some(b)) = (new_main, new_partner) {
                for c in &mut self.timeline.clips {
                    if c.id == a { c.linked_clip_id = Some(b.clone()); }
                    else if c.id == b { c.linked_clip_id = Some(a.clone()); }
                }
            }
        }
    }

    fn split_one(&mut self, id: &str, at: f64) -> Option<String> {
        let i = self.timeline.clips.iter().position(|c| c.id == id)?;
        let mut right = self.timeline.clips[i].clone();
        let left = at - right.start;
        if left < 0.1 || right.duration - left < 0.1 { return None; }
        self.next_id += 1;
        right.id = format!("clip{}", self.next_id);
        right.extra.insert("offset".into(), (offset(&right) + left).into());
        right.start = at;
        right.duration -= left;
        self.timeline.clips[i].duration = left;
        self.sync_look();
        let saved = if self.active.as_deref() == Some(id) { Some(LOOK.iter().filter_map(|k| Some((*k, *self.vals.get(k)?))).collect()) } else { self.looks.get(id).cloned() };
        if let Some(s) = saved { self.looks.insert(right.id.clone(), s); }
        let keys = if self.active.as_deref() == Some(id) {
            KEYS.iter().filter_map(|k| Some((*k, (self.keys.get(k)?.clone(), *self.preset_of.get(k).unwrap_or(&0))))).collect()
        } else { self.clip_keys.get(id).cloned().unwrap_or_default() };
        self.clip_keys.insert(right.id.clone(), keys);
        let new_id = right.id.clone();
        self.timeline.clips.push(right);
        self.shown = None;
        Some(new_id)
    }

    /// Drag a clip (and its linked partner, if any). part: -1 left edge, 0 body, 1 right edge. `dt` is in seconds.
    pub fn drag_clip(&mut self, id: &str, part: i8, dt: f64) {
        let partner = self.timeline.clips.iter().find(|c| c.id == id).and_then(|c| c.linked_clip_id.clone());
        self.drag_one(id, part, dt);
        if let Some(pid) = partner { self.drag_one(&pid, part, dt); }
    }

    fn drag_one(&mut self, id: &str, part: i8, dt: f64) {
        let source = self.timeline.clips.iter().find(|c| c.id == id)
            .and_then(|c| self.library.iter().find(|m| Some(m.path.as_str()) == c.extra.get("path").and_then(|v| v.as_str())))
            .map_or(f64::MAX, |m| m.duration);
        let Some(c) = self.timeline.clips.iter_mut().find(|c| c.id == id) else { return };
        match part {
            -1 => {
                let d = dt.max(-offset(c)).max(-c.start).min(c.duration - 0.1);
                let off = offset(c) + d;
                c.extra.insert("offset".into(), off.into());
                c.start += d;
                c.duration -= d;
            }
            1 => c.duration = (c.duration + dt).min(source - offset(c)).max(0.1),
            _ => c.start = (c.start + dt).max(0.),
        }
        self.shown = None;
    }

    /// After a drag, push the clip (and any linked partner) past anything it landed on on the same track.
    pub fn settle(&mut self, id: &str) {
        let partner = self.timeline.clips.iter().find(|c| c.id == id).and_then(|c| c.linked_clip_id.clone());
        self.settle_one(id);
        if let Some(pid) = partner { self.settle_one(&pid); }
    }

    fn settle_one(&mut self, id: &str) {
        let Some(i) = self.timeline.clips.iter().position(|c| c.id == id) else { return };
        let track = self.timeline.clips[i].track;
        let mut others: Vec<(f64, f64)> = self.timeline.clips.iter()
            .filter(|c| c.id != id && c.track == track)
            .map(|c| (c.start, c.end())).collect();
        others.sort_by(|a, b| a.0.total_cmp(&b.0));
        let c = &mut self.timeline.clips[i];
        for (s, e) in others { if c.start < e - 0.001 && c.start + c.duration > s + 0.001 { c.start = e; } }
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
        if hit(none, Key::Delete) || hit(none, Key::Backspace) {
            if let Some(id) = self.selected.take() {
                let partner = self.timeline.clips.iter().find(|c| c.id == id).and_then(|c| c.linked_clip_id.clone());
                let _ = self.timeline.delete_clip(&id);
                if let Some(pid) = partner { let _ = self.timeline.delete_clip(&pid); }
                self.shown = None;
            }
        }

        if hit(none, Key::Equals) || hit(none, Key::Plus) { self.zoom = (self.zoom * 1.4).min(40.); }
        if hit(none, Key::Minus) { self.zoom = (self.zoom / 1.4).max(1.); }
        if hit(none, Key::Backslash) { self.zoom = 1.; self.pan = 0.; }
    }
}
