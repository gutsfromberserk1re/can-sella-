//! Sound. One ffmpeg filter graph builds the mix, and both the export and the preview use it,
//! so what you hear while editing is what ends up in the file.
//!
//! Every clip's Sound controls (volume, pan, fades, five-band EQ, noise reduction, voice
//! enhance, normalise, mute) become a filter chain (`clip_chain`). The chains are joined by
//! `graph`. The preview renders that graph to memory on a worker thread and plays it through the
//! default output device with cpal; the playhead follows the audio clock while it plays.
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use pluto_timeline_core::Clip;
use serde_json::Value;

use crate::edit::offset;
use crate::inspect::{self as ins, Get};
use crate::media::is_still;
use crate::Editor;

/// Export sample rate.
pub const EXPORT_RATE: u32 = 48_000;
/// The preview mix is not rendered past this many seconds (memory: 192 KB per second).
const MAX_PREVIEW_SECONDS: f64 = 30. * 60.;
/// A change has to stay still this long before the preview mix is rendered again.
const DEBOUNCE: Duration = Duration::from_millis(350);

// ---- the mix ----------------------------------------------------------------------------------

/// One clip's contribution to the mix.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub path: String,
    /// Where in the source the clip starts, seconds.
    pub offset: f64,
    pub duration: f64,
    /// Where the clip starts on the timeline, seconds.
    pub start: f64,
    /// ffmpeg filters for the clip's Sound controls (may be empty).
    pub chain: String,
}

/// ffmpeg binary: `ffmpeg/ffmpeg.exe` next to the program, otherwise whatever is on the PATH.
pub fn ffmpeg_path() -> PathBuf {
    let local = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("ffmpeg").join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" })));
    local.filter(|p| p.exists()).unwrap_or_else(|| "ffmpeg".into())
}

/// Filters for one clip's Sound controls, or `None` when the clip is muted.
pub fn clip_chain(get: Get, duration: f64) -> Option<String> {
    if get(ins::MUTE, 0.) > 0.5 { return None; }
    let on = |key: &str| get(key, 0.) > 0.5;
    let mut f: Vec<String> = Vec::new();
    if on("s.nr") { f.push("afftdn=nr=14.4:nf=-35".into()); }
    if on("s.ve") {
        // clean up the low end, add presence and even out the level
        f.push("highpass=f=80".into());
        f.push("equalizer=f=3000:t=q:w=1:g=3".into());
        f.push("acompressor=threshold=-18dB:ratio=3:attack=12:release=140:makeup=2".into());
    }
    for (p, hz) in &ins::EQ {
        let g = p.val(get);
        if g.abs() >= 0.05 { f.push(format!("equalizer=f={hz}:t=o:w=1.5:g={g:.2}")); }
    }
    if on("s.nm") {
        f.push("loudnorm=I=-16:TP=-1.5:LRA=11".into());
        f.push(format!("aresample={EXPORT_RATE}"));
    }
    let vol = ins::VOLUME.val(get);
    if vol.abs() >= 0.05 { f.push(format!("volume={vol:.2}dB")); }
    let pan = ins::PAN.val(get) / 100.;
    if pan.abs() >= 0.005 { f.push(format!("stereotools=balance_out={pan:.3}")); }
    let fin = (ins::FADE_IN.val(get) as f64).min(duration);
    if fin >= 0.05 { f.push(format!("afade=t=in:st=0:d={fin:.3}")); }
    let fout = (ins::FADE_OUT.val(get) as f64).min(duration);
    if fout >= 0.05 { f.push(format!("afade=t=out:st={:.3}:d={fout:.3}", (duration - fout).max(0.))); }
    Some(f.join(","))
}

/// `-i` arguments of one input. A path starting with `lavfi:` is an ffmpeg generator (tests).
pub fn input_args(it: &Item) -> Vec<String> {
    if let Some(src) = it.path.strip_prefix("lavfi:") { return vec!["-f".into(), "lavfi".into(), "-t".into(), format!("{:.4}", it.duration), "-i".into(), src.into()]; }
    vec!["-ss".into(), format!("{:.4}", it.offset), "-t".into(), format!("{:.4}", it.duration), "-i".into(), it.path.clone()]
}

/// The `-filter_complex` text that mixes `items` (inputs numbered from `first_input`) into `[aout]`.
pub fn graph(items: &[Item], first_input: usize, rate: u32) -> String {
    let (mut g, mut labels) = (String::new(), String::new());
    for (i, it) in items.iter().enumerate() {
        let k = first_input + i;
        let ms = (it.start * 1000.).round().max(0.) as i64;
        let chain = if it.chain.is_empty() { String::new() } else { format!("{},", it.chain) };
        g += &format!("[{k}:a]aresample={rate},aformat=channel_layouts=stereo,{chain}atrim=duration={:.4},asetpts=N/SR/TB,adelay={ms}:all=1[a{k}];", it.duration);
        labels += &format!("[a{k}]");
    }
    // level = 0: the limiter only catches peaks, it must not renormalise the whole mix
    g += &format!("{labels}amix=inputs={}:normalize=0:duration=longest,alimiter=limit=0.97:level=0[aout]", items.len());
    g
}

// ---- gathering the items from the editor ------------------------------------------------------

impl Editor {
    /// The stored value of a control for any clip: the inspector's for the selected clip.
    pub fn clip_get<'a>(&'a self, id: &'a str) -> impl Fn(&str, f32) -> f32 + 'a {
        let live = self.active.as_deref() == Some(id);
        let saved = self.looks.get(id);
        move |k: &str, d: f32| *(if live { self.vals.get(k) } else { saved.and_then(|m| m.get(k)) }).unwrap_or(&d)
    }

    /// True when the clip's own file has sound that plays through this clip.
    fn has_sound(&self, c: &Clip) -> bool {
        if c.extra.contains_key("text") { return false; }
        if c.track.is_video() && c.extra.get("audioDetached").and_then(Value::as_bool).unwrap_or(false) { return false; }
        let Some(path) = c.extra.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()) else { return false };
        if is_still(path) { return false; }
        self.library.iter().find(|m| m.path == path).map_or(true, |m| m.has_audio)
    }

    /// Everything that is audible, in timeline order.
    pub fn audio_items(&self) -> Vec<Item> {
        let mut clips: Vec<&Clip> = self.timeline.clips.iter().filter(|c| self.has_sound(c)).collect();
        clips.retain(|c| c.track.is_video() || !self.lane_off[c.track.sort_index().min(11)]);
        clips.sort_by(|a, b| a.start.total_cmp(&b.start));
        let mut out = Vec::new();
        for c in clips {
            let get = self.clip_get(&c.id);
            let Some(chain) = clip_chain(&get, c.duration) else { continue };
            let path = c.extra.get("path").and_then(Value::as_str).unwrap_or_default().to_owned();
            out.push(Item { path, offset: offset(c), duration: c.duration, start: c.start, chain });
        }
        out
    }

    /// Cheap fingerprint of everything that changes the sound.
    pub fn audio_signature(&self) -> u64 {
        let mut h = DefaultHasher::new();
        for c in &self.timeline.clips {
            if !self.has_sound(c) { continue; }
            c.id.hash(&mut h);
            (c.track.sort_index(), c.start.to_bits(), c.duration.to_bits(), offset(c).to_bits()).hash(&mut h);
            c.extra.get("path").and_then(Value::as_str).hash(&mut h);
            if !c.track.is_video() { self.lane_off[c.track.sort_index().min(11)].hash(&mut h); }
            let get = self.clip_get(&c.id);
            for k in ins::SOUND_KEYS { get(k, f32::NAN).to_bits().hash(&mut h); }
        }
        h.finish()
    }

    /// Called once per frame: keeps the preview mix current and starts, stops or moves the sound.
    pub fn update_audio(&mut self, ctx: &eframe::egui::Context) {
        let sig = self.audio_signature();
        let items = if self.audio.wants_items(sig) { Some(self.audio_items()) } else { None };
        let (wake, note) = self.audio.update(sig, items, self.playing, self.head);
        if wake { ctx.request_repaint_after(Duration::from_millis(100)); }
        if let Some(n) = note { self.status = n; }
    }
}

// ---- preview playback -------------------------------------------------------------------------

/// State shared with the audio callback.
struct Shared {
    /// Interleaved stereo i16 at the device rate.
    buf: Mutex<Arc<Vec<i16>>>,
    /// Next frame to play.
    pos: AtomicU64,
    /// Frame to jump to at the next callback (-1 = none).
    seek: AtomicI64,
    playing: AtomicBool,
}

struct Render { sig: u64, cancel: Arc<AtomicBool>, rx: Receiver<Result<Vec<i16>, String>> }

pub struct Engine {
    shared: Arc<Shared>,
    stream: Option<cpal::Stream>,
    rate: u32,
    /// No usable output device (or the stream failed): the playhead then runs on the UI clock.
    unavailable: bool,
    /// Signature of the mix in `shared.buf`.
    loaded: Option<u64>,
    /// The newest requested mix and when it was asked for.
    wanted: Option<(u64, Instant, Option<Vec<Item>>)>,
    render: Option<Render>,
    playing: bool,
    last_head: f32,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            shared: Arc::new(Shared { buf: Mutex::new(Arc::new(Vec::new())), pos: AtomicU64::new(0), seek: AtomicI64::new(-1), playing: AtomicBool::new(false) }),
            stream: None, rate: EXPORT_RATE, unavailable: false, loaded: None, wanted: None, render: None, playing: false, last_head: 0.,
        }
    }
}

/// Fills one output buffer from the shared mix.
fn fill<T: cpal::SizedSample + cpal::FromSample<f32>>(out: &mut [T], channels: usize, sh: &Shared) {
    let buf = sh.buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let playing = sh.playing.load(Ordering::Relaxed);
    let mut pos = sh.pos.load(Ordering::Relaxed) as usize;
    let seek = sh.seek.swap(-1, Ordering::Relaxed);
    if seek >= 0 { pos = seek as usize; }
    let channels = channels.max(1);
    for frame in out.chunks_mut(channels) {
        let (l, r) = if playing && pos * 2 + 1 < buf.len() { (buf[pos * 2] as f32 / 32768., buf[pos * 2 + 1] as f32 / 32768.) } else { (0., 0.) };
        for (ch, s) in frame.iter_mut().enumerate() {
            let v = match (channels, ch) { (1, _) => (l + r) * 0.5, (_, 0) => l, (_, 1) => r, _ => 0. };
            *s = T::from_sample(v);
        }
        if playing { pos += 1; }
    }
    sh.pos.store(pos as u64, Ordering::Relaxed);
}

impl Engine {
    /// Opens the default output device the first time sound is needed.
    fn ensure_stream(&mut self) {
        if self.stream.is_some() || self.unavailable { return; }
        let opened = (|| -> Result<(cpal::Stream, u32), String> {
            let device = cpal::default_host().default_output_device().ok_or("no output device")?;
            let supported = device.default_output_config().map_err(|e| e.to_string())?;
            let (rate, channels, format) = (supported.sample_rate().0, supported.channels() as usize, supported.sample_format());
            let config: cpal::StreamConfig = supported.into();
            let sh = self.shared.clone();
            let err = |e: cpal::StreamError| eprintln!("audio stream: {e}");
            let stream = match format {
                cpal::SampleFormat::F32 => device.build_output_stream(&config, move |d: &mut [f32], _| fill(d, channels, &sh), err, None),
                cpal::SampleFormat::I16 => device.build_output_stream(&config, move |d: &mut [i16], _| fill(d, channels, &sh), err, None),
                cpal::SampleFormat::U16 => device.build_output_stream(&config, move |d: &mut [u16], _| fill(d, channels, &sh), err, None),
                other => return Err(format!("unsupported sample format {other:?}")),
            }.map_err(|e| e.to_string())?;
            stream.play().map_err(|e| e.to_string())?;
            Ok((stream, rate))
        })();
        match opened {
            Ok((stream, rate)) => { self.stream = Some(stream); self.rate = rate; }
            Err(e) => { eprintln!("audio unavailable: {e}"); self.unavailable = true; }
        }
    }

    /// True when a new mix for `sig` still has to be collected by the caller.
    pub fn wants_items(&self, sig: u64) -> bool {
        self.loaded != Some(sig) && self.wanted.as_ref().map(|w| w.0) != Some(sig) && self.render.as_ref().map(|r| r.sig) != Some(sig)
    }

    /// Time the audio clock is at, when it is running the show.
    pub fn clock(&self) -> Option<f32> {
        (self.playing && self.stream.is_some() && self.loaded.is_some()).then(|| self.shared.pos.load(Ordering::Relaxed) as f32 / self.rate as f32)
    }

    /// Next playhead position while playing: the audio clock, or the UI clock when there is none.
    /// A playhead that was moved by the user is followed by the sound.
    pub fn advance(&mut self, head: f32, dt: f32) -> f32 {
        let moved = (head - self.last_head).abs() > 0.2;
        let next = match self.clock() {
            Some(t) if !moved => t.max(head),
            _ => { if moved { self.seek(head); } head + dt }
        };
        self.last_head = next;
        next
    }

    fn seek(&mut self, head: f32) {
        self.shared.seek.store((head.max(0.) as f64 * self.rate as f64) as i64, Ordering::Relaxed);
        self.shared.pos.store((head.max(0.) as f64 * self.rate as f64) as u64, Ordering::Relaxed);
    }

    /// Returns (wake again soon, a message for the status line).
    pub fn update(&mut self, sig: u64, items: Option<Vec<Item>>, playing: bool, head: f32) -> (bool, Option<String>) {
        let mut note = None;

        // a new request restarts the wait, and drops a render that is already out of date
        if let Some(items) = items {
            self.wanted = Some((sig, Instant::now(), Some(items)));
            if let Some(r) = self.render.take() { r.cancel.store(true, Ordering::Relaxed); }
        }
        // a finished render replaces the mix that is playing
        if let Some(r) = &self.render {
            if let Ok(res) = r.rx.try_recv() {
                let sig = r.sig;
                self.render = None;
                match res {
                    Ok(samples) => {
                        *self.shared.buf.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(samples);
                        self.loaded = Some(sig);
                        if self.playing { self.seek(self.last_head); }
                    }
                    Err(e) => {
                        *self.shared.buf.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(Vec::new());
                        self.loaded = Some(sig);
                        if !e.is_empty() { note = Some(e); }
                    }
                }
            }
        }
        // start rendering once the edit has settled (at once when the sound is wanted now)
        if self.render.is_none() && self.loaded != Some(sig) {
            if let Some((wsig, at, items)) = self.wanted.as_mut() {
                if *wsig == sig && (playing || at.elapsed() >= DEBOUNCE) {
                    let items = items.take().unwrap_or_default();
                    self.ensure_stream();
                    if self.unavailable || items.is_empty() {
                        // nothing to play (or nowhere to play it): an empty mix is "loaded"
                        *self.shared.buf.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(Vec::new());
                        self.loaded = Some(sig);
                    } else {
                        let cancel = Arc::new(AtomicBool::new(false));
                        let (tx, rx) = channel();
                        let (c2, rate) = (cancel.clone(), self.rate);
                        std::thread::spawn(move || { tx.send(render_mix(&items, rate, &c2)).ok(); });
                        self.render = Some(Render { sig, cancel, rx });
                    }
                    self.wanted = None;
                }
            }
        }

        // play / pause / follow the playhead
        if playing {
            self.ensure_stream();
            if !self.playing { self.seek(head); self.last_head = head; }
            else if let Some(t) = self.clock() { if (t - head).abs() > 0.3 { self.seek(head); } }
        }
        self.playing = playing;
        self.shared.playing.store(playing && self.loaded.is_some() && !self.unavailable, Ordering::Relaxed);

        let busy = self.render.is_some() || self.wanted.is_some();
        (busy, note)
    }
}

/// Renders the whole mix to interleaved stereo i16 at `rate`. Blocking; run on a worker thread.
fn render_mix(items: &[Item], rate: u32, cancel: &AtomicBool) -> Result<Vec<i16>, String> {
    use std::io::Read;
    let mut cmd = Command::new(ffmpeg_path());
    cmd.args(["-v", "error", "-nostdin"]);
    for it in items { cmd.args(input_args(it)); }
    cmd.args(["-filter_complex", &graph(items, 0, rate), "-map", "[aout]", "-t", &MAX_PREVIEW_SECONDS.to_string(), "-f", "s16le", "-ar", &rate.to_string(), "-ac", "2", "pipe:1"]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null());
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; cmd.creation_flags(0x0800_0000); }
    let mut child = cmd.spawn().map_err(|e| format!("Sound preview needs ffmpeg ({e})"))?;
    let mut out = child.stdout.take().ok_or("no ffmpeg output")?;
    let mut bytes: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 1 << 16];
    loop {
        if cancel.load(Ordering::Relaxed) { child.kill().ok(); child.wait().ok(); return Err(String::new()); }
        match out.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    let ok = child.wait().map(|s| s.success()).unwrap_or(false);
    if !ok && bytes.is_empty() { return Err("Could not mix the sound for the preview".into()); }
    Ok(bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect())
}

// ---- tests ------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn get_from<'a>(m: &'a HashMap<&'static str, f32>) -> impl Fn(&str, f32) -> f32 + 'a { move |k, d| *m.get(k).unwrap_or(&d) }

    fn chain_with(over: &[(&'static str, f32)], duration: f64) -> Option<String> {
        let m: HashMap<&'static str, f32> = over.iter().copied().collect();
        let out = clip_chain(&get_from(&m), duration);
        out
    }
    /// Normalised value for a real value of control `p`.
    fn n(p: &ins::P, real: f32) -> (&'static str, f32) { (p.key, p.norm(real)) }

    #[test]
    fn untouched_controls_add_no_filters() {
        assert_eq!(chain_with(&[], 5.).as_deref(), Some(""));
    }

    #[test]
    fn mute_removes_the_clip() {
        assert_eq!(chain_with(&[(ins::MUTE, 1.)], 5.), None);
    }

    #[test]
    fn every_sound_control_adds_its_filter() {
        let c = |over: &[(&'static str, f32)]| chain_with(over, 4.).unwrap();
        assert!(c(&[n(&ins::VOLUME, -6.)]).contains("volume=-6.00dB"));
        assert!(c(&[n(&ins::PAN, 50.)]).contains("stereotools=balance_out=0.500"));
        assert!(c(&[n(&ins::FADE_IN, 1.5)]).contains("afade=t=in:st=0:d=1.500"));
        assert!(c(&[n(&ins::FADE_OUT, 1.)]).contains("afade=t=out:st=3.000:d=1.000"));
        for (i, (p, hz)) in ins::EQ.iter().enumerate() {
            let s = c(&[n(p, 6.)]);
            assert!(s.contains(&format!("equalizer=f={hz}:")), "eq band {i}: {s}");
        }
        assert!(c(&[("s.nr", 1.)]).contains("afftdn"));
        assert!(c(&[("s.ve", 1.)]).contains("acompressor"));
        assert!(c(&[("s.nm", 1.)]).contains("loudnorm"));
    }

    #[test]
    fn fades_never_exceed_the_clip() {
        let s = chain_with(&[n(&ins::FADE_OUT, 10.)], 2.).unwrap();
        assert!(s.contains("afade=t=out:st=0.000:d=2.000"), "{s}");
    }

    #[test]
    fn graph_joins_every_item() {
        let items = vec![
            Item { path: "a.wav".into(), offset: 0., duration: 2., start: 0., chain: String::new() },
            Item { path: "b.wav".into(), offset: 1., duration: 3., start: 1.5, chain: "volume=-3.00dB".into() },
        ];
        let g = graph(&items, 1, 48000);
        assert!(g.contains("[1:a]") && g.contains("[2:a]") && g.contains("adelay=1500:all=1[a2]"));
        assert!(g.contains("amix=inputs=2") && g.ends_with("[aout]"));
    }

    // ---- measured against ffmpeg (skipped where it is not installed) ----

    fn ffmpeg_ok() -> bool { Command::new(ffmpeg_path()).arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false) }

    /// Renders a 440 Hz sine (amplitude 0.25, mono, so 0.125 rms on each stereo channel) through `chain` and returns stereo samples.
    fn render(chain: &str, duration: f64, start: f64) -> Vec<(f32, f32)> { render_gain(chain, duration, start, 2.) }
    /// Same, with the tone scaled by `gain` first (lavfi's sine is 0.125, so 2 gives 0.25).
    fn render_gain(chain: &str, duration: f64, start: f64, gain: f32) -> Vec<(f32, f32)> {
        let item = Item { path: format!("lavfi:sine=frequency=440:sample_rate=48000:duration={duration}"), offset: 0., duration, start, chain: chain.into() };
        let mut cmd = Command::new(ffmpeg_path());
        cmd.args(["-v", "error", "-nostdin"]).args(input_args(&item));
        // 0.25 amplitude on both channels
        cmd.args(["-filter_complex", &format!("[0:a]volume={gain}[x];{}", graph(&[item.clone()], 0, 48000).replace("[0:a]", "[x]")), "-map", "[aout]", "-f", "s16le", "-ar", "48000", "-ac", "2", "pipe:1"]);
        let out = cmd.output().expect("ffmpeg");
        assert!(out.status.success(), "ffmpeg failed: {}", String::from_utf8_lossy(&out.stderr));
        out.stdout.chunks_exact(4).map(|b| (i16::from_le_bytes([b[0], b[1]]) as f32 / 32768., i16::from_le_bytes([b[2], b[3]]) as f32 / 32768.)).collect()
    }
    fn rms(v: &[f32]) -> f32 { (v.iter().map(|x| x * x).sum::<f32>() / v.len().max(1) as f32).sqrt() }
    fn rms_range(s: &[(f32, f32)], a: f64, b: f64) -> (f32, f32) {
        let (i, j) = ((a * 48000.) as usize, ((b * 48000.) as usize).min(s.len()));
        (rms(&s[i..j].iter().map(|x| x.0).collect::<Vec<_>>()), rms(&s[i..j].iter().map(|x| x.1).collect::<Vec<_>>()))
    }

    #[test]
    fn volume_pan_and_fades_change_the_signal_as_named() {
        if !ffmpeg_ok() { eprintln!("ffmpeg missing, skipped"); return; }
        let base = rms_range(&render("", 3., 0.), 0.5, 2.5);
        // a 0.25 mono tone spread over two channels sits 3 dB lower on each: 0.25 / sqrt(2) / sqrt(2)
        assert!((base.0 - 0.125).abs() < 0.01 && (base.1 - 0.125).abs() < 0.01, "reference level {base:?}");

        // -6 dB halves the amplitude
        let v = rms_range(&render(&chain_with(&[n(&ins::VOLUME, -6.)], 3.).unwrap(), 3., 0.), 0.5, 2.5);
        assert!((v.0 / base.0 - 0.5012).abs() < 0.02, "volume -6 dB gave ratio {}", v.0 / base.0);
        // +6 dB doubles it
        let v = rms_range(&render(&chain_with(&[n(&ins::VOLUME, 6.)], 3.).unwrap(), 3., 0.), 0.5, 2.5);
        assert!((v.0 / base.0 - 1.995).abs() < 0.05, "volume +6 dB gave ratio {}", v.0 / base.0);

        // pan right quiets the left channel only
        let p = rms_range(&render(&chain_with(&[n(&ins::PAN, 100.)], 3.).unwrap(), 3., 0.), 0.5, 2.5);
        assert!(p.0 < base.0 * 0.1 && p.1 > base.1 * 0.9, "pan right gave {p:?}");
        let p = rms_range(&render(&chain_with(&[n(&ins::PAN, -100.)], 3.).unwrap(), 3., 0.), 0.5, 2.5);
        assert!(p.1 < base.1 * 0.1 && p.0 > base.0 * 0.9, "pan left gave {p:?}");

        // fades: silent at the very start / end, full level in the middle
        let f = render(&chain_with(&[n(&ins::FADE_IN, 1.), n(&ins::FADE_OUT, 1.)], 3.).unwrap(), 3., 0.);
        let (head, mid, tail) = (rms_range(&f, 0., 0.1).0, rms_range(&f, 1.2, 1.8).0, rms_range(&f, 2.9, 3.).0);
        assert!(head < 0.25 * base.0 && tail < 0.25 * base.0 && mid > 0.9 * base.0, "fade shape {head} {mid} {tail}");
    }

    #[test]
    fn clips_start_where_the_timeline_says() {
        if !ffmpeg_ok() { eprintln!("ffmpeg missing, skipped"); return; }
        let s = render("", 2., 1.5);
        assert!(s.len() as f64 / 48000. > 3.4, "mix is {} s long", s.len() as f64 / 48000.);
        let (before, after) = (rms_range(&s, 0.2, 1.3).0, rms_range(&s, 2., 3.).0);
        assert!(before < 0.005 && after > 0.1, "silence before {before}, sound after {after}");
    }

    #[test]
    fn equalizer_bands_boost_and_cut_their_own_frequency() {
        if !ffmpeg_ok() { eprintln!("ffmpeg missing, skipped"); return; }
        // the test tone is 440 Hz, which sits between the 250 Hz and 1 kHz bands (1.5 octaves wide)
        let base = rms_range(&render("", 3., 0.), 0.5, 2.5).0;
        let boost = rms_range(&render(&chain_with(&[n(&ins::EQ[1].0, 12.)], 3.).unwrap(), 3., 0.), 0.5, 2.5).0;
        let cut = rms_range(&render(&chain_with(&[n(&ins::EQ[1].0, -12.)], 3.).unwrap(), 3., 0.), 0.5, 2.5).0;
        let far = rms_range(&render(&chain_with(&[n(&ins::EQ[4].0, 12.)], 3.).unwrap(), 3., 0.), 0.5, 2.5).0;
        assert!(boost > base * 1.5, "250 Hz boost left 440 Hz at {}", boost / base);
        assert!(cut < base * 0.7, "250 Hz cut left 440 Hz at {}", cut / base);
        assert!((far / base - 1.).abs() < 0.1, "12 kHz boost moved 440 Hz by {}", far / base);
    }

    #[test]
    fn enhance_toggles_change_the_signal() {
        if !ffmpeg_ok() { eprintln!("ffmpeg missing, skipped"); return; }
        let base = render("", 4., 0.);
        // normalise brings a quiet tone (-26 LUFS) up towards -16 LUFS
        let quiet = render_gain("", 6., 0., 0.4);
        let nm = render_gain(&chain_with(&[("s.nm", 1.)], 6.).unwrap(), 6., 0., 0.4);
        assert!(rms_range(&nm, 3., 5.).0 > rms_range(&quiet, 3., 5.).0 * 1.5, "normalise did not raise a quiet clip");
        // voice enhance high-passes at 80 Hz and compresses: the level of a 440 Hz tone changes
        let ve = render(&chain_with(&[("s.ve", 1.)], 4.).unwrap(), 4., 0.);
        let (a, b) = (rms_range(&ve, 1., 3.).0, rms_range(&base, 1., 3.).0);
        assert!((a / b - 1.).abs() > 0.03, "voice enhance changed nothing ({a} vs {b})");
        // noise reduction is a spectral denoiser: it must still pass a clean tone through
        let nr = render(&chain_with(&[("s.nr", 1.)], 4.).unwrap(), 4., 0.);
        assert!(rms_range(&nr, 1., 3.).0 > 0.05, "noise reduction removed the tone");
    }
}
