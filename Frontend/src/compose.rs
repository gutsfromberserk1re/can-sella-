//! Turns the timeline at one instant into a stack of GPU layers and renders it.
//! Preview and export both call `render_frame`, so what you see is what you
//! export: same ordering, same keyframe evaluation, same transitions, same
//! shader. Ported from Stella's `render_wgpu_export_frame`.
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};

use pluto_timeline_core::Clip;
use serde_json::{json, Value};

use crate::decoder::DecoderPool;
use crate::edit::offset;
use crate::gpu::{GpuLayerFrame, GpuPreviewRenderer, LayerUniforms, SharedGlPreviewFrame};
use crate::media::is_still;

/// Everything the renderer needs, detached from the UI so a worker thread can own it.
pub struct Snapshot {
    pub clips: Vec<Clip>,
    /// `props` tree per clip id (transform + colour), in Stella's schema.
    pub props: BTreeMap<String, Value>,
    /// Keyframe list per clip id, in Stella's schema.
    pub keyframes: BTreeMap<String, Value>,
    /// Changes whenever anything that affects the picture changes.
    pub sig: u64,
}

impl Snapshot {
    pub fn new(clips: Vec<Clip>, props: BTreeMap<String, Value>, keyframes: BTreeMap<String, Value>) -> Self {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for c in &clips {
            c.id.hash(&mut h);
            c.track.sort_index().hash(&mut h);
            c.start.to_bits().hash(&mut h);
            c.duration.to_bits().hash(&mut h);
            offset(c).to_bits().hash(&mut h);
            c.extra.get("path").and_then(Value::as_str).hash(&mut h);
            c.extra.get("transitionOut").map(Value::to_string).hash(&mut h);
        }
        for (k, v) in props.iter().chain(keyframes.iter()) { k.hash(&mut h); v.to_string().hash(&mut h); }
        Self { clips, props, keyframes, sig: h.finish() }
    }
}

// ---- inspector values -> Stella property schema --------------------------------

/// Candela's sliders are normalised 0..1 (0.5 = neutral for the bipolar ones).
/// `get(key, default)` reads one of them.
pub fn props_from_vals(get: &dyn Fn(&str, f32) -> f32) -> Value {
    let signed = |k: &str| ((get(k, 0.5) * 2. - 1.) * 100.) as f64;
    let scale = (get("t.scale", 0.5) * 200.) as f64;
    let mut v = json!({
        "transform": {
            "scale": { "w": scale, "h": scale },
            "rotation": (get("t.rot", 0.) * 360.) as f64,
            "opacity": (get("t.op", 1.) * 100.) as f64,
            "position": {
                "x": ((get("t.x", 0.5) - 0.5) * 2. * 960.) as f64,
                "y": ((get("t.y", 0.5) - 0.5) * 2. * 540.) as f64,
            },
        },
        "colors": {
            "light": {
                "exposure": signed("c.exp"), "contrast": signed("c.con"), "brightness": signed("c.bri"),
                "highlights": signed("c.hi"), "blacks": signed("c.blk"), "shadows": signed("c.sh"),
            },
            "color": { "temperature": signed("c.temp"), "saturation": signed("c.sat"), "vibrance": signed("c.vib") },
        },
    });
    v["colors"]["hsl"] = hsl_from_vals(get);
    v["colors"]["grading"] = grading_from_vals(get, signed("c.tint") / 100.);
    v["effects"] = effects_from_vals(get);
    v
}

/// Colour wheel keys: (x, y, luma) per wheel. x/y are the wheel's on-screen offset (unit disc, y down).
pub const WHEEL_KEYS: [[&str; 3]; 4] = [
    ["w.lx", "w.ly", "w.ll"], // shadows
    ["w.mx", "w.my", "w.ml"], // midtones
    ["w.hx", "w.hy", "w.hl"], // highlights
    ["w.ox", "w.oy", "w.ol"], // master (added to all three)
];
/// HSL mixer keys: hue / saturation / lightness for "all" and the eight hue bands.
pub const HSL_KEYS: [[&str; 3]; 9] = [
    ["hsl0.h", "hsl0.s", "hsl0.l"], ["hsl1.h", "hsl1.s", "hsl1.l"], ["hsl2.h", "hsl2.s", "hsl2.l"],
    ["hsl3.h", "hsl3.s", "hsl3.l"], ["hsl4.h", "hsl4.s", "hsl4.l"], ["hsl5.h", "hsl5.s", "hsl5.l"],
    ["hsl6.h", "hsl6.s", "hsl6.l"], ["hsl7.h", "hsl7.s", "hsl7.l"], ["hsl8.h", "hsl8.s", "hsl8.l"],
];
/// Per-effect inspector keys (same order as the Effects tab tiles): applied, amount, radius.
pub const FX_ON: [&str; 8] = ["fx0.on", "fx1.on", "fx2.on", "fx3.on", "fx4.on", "fx5.on", "fx6.on", "fx7.on"];
pub const FX_AMOUNT: [&str; 8] = ["fx0.a", "fx1.a", "fx2.a", "fx3.a", "fx4.a", "fx5.a", "fx6.a", "fx7.a"];
pub const FX_RADIUS: [&str; 8] = ["fx0.r", "fx1.r", "fx2.r", "fx3.r", "fx4.r", "fx5.r", "fx6.r", "fx7.r"];
/// Every inspector key stored per clip (besides keyframes).
pub fn look_keys() -> Vec<&'static str> {
    let mut k = vec!["t.scale", "t.rot", "t.op", "t.x", "t.y", "c.exp", "c.con", "c.bri", "c.hi", "c.blk", "c.sh", "c.temp", "c.tint", "c.sat", "c.vib"];
    for w in WHEEL_KEYS { k.extend(w); }
    for h in HSL_KEYS { k.extend(h); }
    k.extend(FX_ON); k.extend(FX_AMOUNT); k.extend(FX_RADIUS);
    k
}

/// Stella schema `props.colors.hsl.<band>`: hue in degrees, saturation / lightness in -100..100.
fn hsl_from_vals(get: &dyn Fn(&str, f32) -> f32) -> Value {
    let mut bands = serde_json::Map::new();
    for (i, [h, s, l]) in HSL_KEYS.iter().enumerate() {
        bands.insert(i.to_string(), json!({
            "hue": ((get(h, 0.5) - 0.5) * 360.) as f64,
            "saturation": ((get(s, 0.5) - 0.5) * 200.) as f64,
            "lightness": ((get(l, 0.5) - 0.5) * 200.) as f64,
        }));
    }
    Value::Object(bands)
}

/// Stella schema `props.colors.grading.{shadows,tint,highlights}` = {hue deg, amount 0..100}.
/// "tint" is Stella's name for the midtone band. The master wheel and the Tint slider
/// (green <-> magenta) are folded into all three bands as extra vectors on the same wheel plane.
fn grading_from_vals(get: &dyn Fn(&str, f32) -> f32, tint: f64) -> Value {
    let wheel = |k: &[&str; 3]| (get(k[0], 0.) as f64, get(k[1], 0.) as f64);
    let master = wheel(&WHEEL_KEYS[3]);
    // direction on the UI wheel for a hue in degrees (UI wheel hue = atan2(y, x) + 100 degrees)
    let toward = |hue_deg: f64, amount: f64| { let a = (hue_deg - 100.).to_radians(); (a.cos() * amount, a.sin() * amount) };
    let tint_vec = if tint >= 0. { toward(300., tint * 0.5) } else { toward(120., -tint * 0.5) };
    let band = |k: &[&str; 3]| {
        let (x, y) = wheel(k);
        let (x, y) = (x + master.0 + tint_vec.0, y + master.1 + tint_vec.1);
        let amount = (x.hypot(y).min(1.) * 100.).round();
        let hue = (y.atan2(x).to_degrees() + 100.).rem_euclid(360.);
        json!({ "hue": hue, "amount": amount })
    };
    json!({ "shadows": band(&WHEEL_KEYS[0]), "tint": band(&WHEEL_KEYS[1]), "highlights": band(&WHEEL_KEYS[2]) })
}

/// Stella schema `props.effects.*` for the eight Effects-tab tiles.
fn effects_from_vals(get: &dyn Fn(&str, f32) -> f32) -> Value {
    let mut fx = serde_json::Map::new();
    let on = |i: usize| get(FX_ON[i], 0.) > 0.5;
    let amount = |i: usize| (get(FX_AMOUNT[i], 0.4) * 100.) as f64; // 0..100 %
    let radius = |i: usize| (get(FX_RADIUS[i], 0.24) * 50.) as f64; // 0..50 px
    if on(0) { fx.insert("blur".into(), json!({ "enabled": true, "amount": amount(0), "mode": "gaussian" })); }
    if on(1) { fx.insert("halation".into(), json!({ "enabled": true, "amount": amount(1), "radius": (radius(1) * 1.3).clamp(1., 64.), "threshold": 70, "warmth": 70 })); }
    if on(2) { fx.insert("vignette".into(), json!({ "enabled": true, "amount": amount(2), "midpoint": 50, "feather": 50, "roundness": 0 })); }
    if on(3) { fx.insert("grain".into(), json!({ "enabled": true, "amount": amount(3), "size": 30, "roughness": 50 })); }
    if on(4) { fx.insert("sharpen".into(), json!({ "enabled": true, "amount": amount(4), "radius": radius(4).clamp(3., 23.), "threshold": 10 })); }
    if on(5) { fx.insert("chromatic".into(), json!({ "enabled": true, "amount": amount(5), "offset": 0, "angle": 0 })); }
    if on(6) { fx.insert("pixelate".into(), json!({ "enabled": true, "size": radius(6).max(2.), "blend": 100 })); }
    if on(7) { // "Glitch": no dedicated effect in the shader, so scanlines plus a slight wobble
        fx.insert("scanlines".into(), json!({ "enabled": true, "spacing": 4, "amount": amount(7) }));
        fx.insert("sineWaves".into(), json!({ "enabled": true, "amount": amount(7) * 0.3, "frequency": 3.5, "speed": 1.2 }));
    }
    Value::Object(fx)
}

/// One keyframed inspector property: key name, its keys `(time, normalised value)` and easing preset.
pub type KeyTrack<'a> = (&'a str, &'a [(f32, f32)], usize);

/// Candela's easing presets as Stella cubic-bezier curves (None = linear).
fn preset_curve(preset: usize) -> Option<[f64; 4]> {
    match preset {
        1 => Some([0.32, 0.0, 0.67, 0.0]),  // ease in
        2 => Some([0.33, 1.0, 0.68, 1.0]),  // ease out
        3 => Some([0.42, 0.0, 0.58, 1.0]),  // ease in out
        _ => None,                          // linear; hold is built from an extra key
    }
}

/// Builds Stella's keyframe list (`properties` form, one entry per key and
/// property so every property keeps its own easing).
pub fn keyframes_from_tracks(tracks: &[KeyTrack]) -> Value {
    let mut frames = Vec::<Value>::new();
    for (name, keys, preset) in tracks {
        let paths: &[(&str, fn(f32) -> f64)] = match *name {
            "kf.x" => &[("transform.position.x", |v| ((v - 0.5) * 2. * 960.) as f64)],
            "kf.y" => &[("transform.position.y", |v| ((v - 0.5) * 2. * 540.) as f64)],
            "kf.scale" => &[("transform.scale.w", |v| (v * 200.) as f64), ("transform.scale.h", |v| (v * 200.) as f64)],
            "kf.rot" => &[("transform.rotation", |v| (v * 360.) as f64)],
            "kf.op" => &[("transform.opacity", |v| (v * 100.) as f64)],
            _ => continue, // crop / distort are not driven by the renderer yet
        };
        let mut sorted = keys.to_vec();
        sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (i, (time, value)) in sorted.iter().enumerate() {
            let props: Vec<Value> = paths.iter().map(|(p, f)| json!({ "path": p, "value": f(*value) })).collect();
            let mut frame = json!({ "time": *time as f64, "properties": props });
            if let Some(curve) = preset_curve(*preset) { frame["curve"] = json!(curve); }
            frames.push(frame);
            // Hold: stay on this value until just before the next key.
            if *preset == 4 {
                if let Some((next, _)) = sorted.get(i + 1) {
                    let at = (*next as f64 - 0.0005).max(*time as f64 + 0.0001);
                    let props: Vec<Value> = paths.iter().map(|(p, f)| json!({ "path": p, "value": f(*value) })).collect();
                    frames.push(json!({ "time": at, "properties": props }));
                }
            }
        }
    }
    Value::Array(frames)
}

// ---- transitions -----------------------------------------------------------------

pub const TRANSITIONS: [&str; 11] = ["crossfade", "wipe", "iris", "slide", "dip", "zoom", "spin", "blur", "checker", "push", "flash"];

fn transition_out(clip: &Clip) -> Option<(String, f64)> {
    let transition = clip.extra.get("transitionOut")?;
    let stored = transition["type"].as_str()?;
    let kind = match stored {
        "none" => return None,
        "crossfade" | "fade" | "dissolve" => "crossfade",
        "wipe" | "wipeleft" => "wipe",
        "iris" | "circleopen" => "iris",
        "slide" | "slideleft" => "slide",
        "dip" | "fadeblack" => "dip",
        "zoom" | "zoomin" => "zoom",
        "blur" | "hblur" => "blur",
        "checker" | "pixelize" => "checker",
        "push" | "pushleft" => "push",
        "flash" | "whiteflash" => "flash",
        other => other,
    };
    if !matches!(kind,
        "fade" | "crossfade" | "dissolve" | "dip" | "wipe" | "wipeleft" | "wiperight" | "wipeup" | "wipedown" |
        "diagtl" | "diagtr" | "diagbl" | "diagbr" | "slide" | "slideleft" | "slideright" | "slideup" | "slidedown" |
        "iris" | "circleopen" | "circleclose" | "radial" | "zoom" | "zoomin" | "spin" | "blur" | "checker" | "push" | "flash")
    { return None; }
    let duration = transition["duration"].as_f64().filter(|v| v.is_finite()).unwrap_or(1.0).clamp(0.0, 2.0);
    Some((kind.to_owned(), duration))
}

/// The transition joining `left` to the clip that directly follows it on the same track.
pub fn transition_between(left: &Clip, right: &Clip) -> Option<(String, f64)> {
    if left.track != right.track || (left.end() - right.start).abs() > 0.04 { return None; }
    let (mut kind, requested) = transition_out(left)?;
    if kind == "wipe" || kind == "slide" {
        let angle = left.extra.get("transitionOut").and_then(|t| t["angle"].as_f64())
            .filter(|v| v.is_finite()).unwrap_or(0.0).clamp(-180.0, 180.0);
        kind = format!("{kind}@{angle:.3}");
    }
    // One effective duration shared by preview and export, limited by both clips.
    let duration = requested.min(left.duration * 0.5).min(right.duration * 0.5);
    (duration > 0.0).then_some((kind, duration))
}

/// The clip that follows `clip` on its track closely enough to be joined to it.
pub fn next_on_track<'a>(clips: &'a [Clip], clip: &Clip) -> Option<&'a Clip> {
    clips.iter().filter(|c| c.id != clip.id && c.track == clip.track && (clip.end() - c.start).abs() <= 0.04)
        .min_by(|a, b| a.start.total_cmp(&b.start))
}

/// Neighbour pairs within each video lane only, so an overlay on V2 never breaks a V1 join.
fn neighbour_pairs(clips: &[&Clip]) -> Vec<(usize, usize)> {
    let mut order: Vec<usize> = (0..clips.len()).collect();
    order.sort_by(|a, b| {
        clips[*a].track.sort_index().cmp(&clips[*b].track.sort_index())
            .then_with(|| clips[*a].start.total_cmp(&clips[*b].start))
            .then_with(|| clips[*a].id.cmp(&clips[*b].id))
    });
    order.windows(2).filter_map(|p| (clips[p[0]].track == clips[p[1]].track).then_some((p[0], p[1]))).collect()
}

fn layer_order(a: &&Clip, b: &&Clip) -> std::cmp::Ordering {
    a.track.sort_index().cmp(&b.track.sort_index())
        .then_with(|| a.start.total_cmp(&b.start))
        .then_with(|| a.id.cmp(&b.id))
}

// The incoming shot keeps moving while it is revealed: use source handles
// before the edit when they exist, otherwise eat the first `duration` seconds.
fn preroll_source_time(source_offset: f64, duration: f64, elapsed: f64) -> f64 {
    (source_offset.max(0.0) - duration.max(0.0)).max(0.0) + elapsed.max(0.0)
}
fn postroll_source_offset(source_offset: f64, duration: f64) -> f64 { source_offset.max(duration.max(0.0)) }

// ---- the frame ---------------------------------------------------------------------

/// True if any clip contributes to the picture at `at`.
pub fn has_picture(snap: &Snapshot, at: f64) -> bool {
    let video: Vec<&Clip> = snap.clips.iter().filter(|c| c.track.is_video()).collect();
    if video.iter().any(|c| at + 1e-7 >= c.start && at < c.end() - 1e-7) { return true; }
    neighbour_pairs(&video).into_iter().any(|(l, r)| {
        transition_between(video[l], video[r]).is_some_and(|(_, d)| at + 1e-7 >= video[r].start - d && at < video[r].start)
    })
}

/// Renders the timeline at `at` seconds into a `width` x `height` RGBA frame.
/// With `lenient` a layer that fails to decode is skipped instead of failing the
/// frame; the second value counts skipped layers.
pub fn render_frame(snap: &Snapshot, pool: &mut DecoderPool, at: f64, width: u32, height: u32, lenient: bool) -> Result<(Vec<u8>, usize), String> {
    let (frames, skipped) = collect_layers(snap, pool, at, width, height, lenient)?;
    let layers = as_gpu_layers(&frames);
    GpuPreviewRenderer::composite_rgba(&layers, width, height).map(|p| (p, skipped))
}

/// Same frame, but left on the GPU as a native GL texture shared with the UI
/// (Windows WGL only; errors elsewhere so the caller falls back to `render_frame`).
pub fn render_frame_shared(snap: &Snapshot, pool: &mut DecoderPool, at: f64, width: u32, height: u32) -> Result<SharedGlPreviewFrame, String> {
    let (frames, _) = collect_layers(snap, pool, at, width, height, false)?;
    let layers = as_gpu_layers(&frames);
    GpuPreviewRenderer::composite_shared_gl(&layers, width, height)
}

type LayerSet = Vec<(String, crate::decoder::DecodedFrame, LayerUniforms)>;

fn as_gpu_layers(frames: &LayerSet) -> Vec<GpuLayerFrame<'_>> {
    frames.iter().map(|(key, f, u)| GpuLayerFrame {
        key: key.as_str(), source_key: key.as_str(), pixels: f.rgba.as_slice(), width: f.width, height: f.height, uniforms: *u,
    }).collect()
}

/// Decodes every layer that contributes at `at` and builds its uniforms.
fn collect_layers(snap: &Snapshot, pool: &mut DecoderPool, at: f64, width: u32, height: u32, lenient: bool) -> Result<(LayerSet, usize), String> {
    let mut video: Vec<&Clip> = snap.clips.iter().filter(|c| c.track.is_video()).collect();
    video.sort_by(layer_order);

    // transitions in effect at `at`
    let mut incoming: HashMap<String, (String, f64)> = HashMap::new();
    let mut outgoing: HashMap<String, (String, f64)> = HashMap::new();
    let mut context: HashMap<String, f64> = HashMap::new();
    for (l, r) in neighbour_pairs(&video) {
        let (left, right) = (video[l], video[r]);
        let Some((kind, duration)) = transition_between(left, right) else { continue };
        let start = right.start - duration;
        if at + 1e-7 >= start && at < right.end() - 1e-7 { context.insert(right.id.clone(), duration); }
        if at + 1e-7 >= start && at < right.start - 1e-7 {
            incoming.insert(right.id.clone(), (kind.clone(), duration));
            if kind == "dip" || kind == "push" { outgoing.insert(left.id.clone(), (kind, duration)); }
        }
    }

    let mut active: Vec<&Clip> = video.iter().copied().filter(|c| at + 1e-7 >= c.start && at < c.end() - 1e-7).collect();
    for clip in &video {
        if incoming.contains_key(&clip.id) && !active.iter().any(|c| c.id == clip.id) { active.push(clip); }
    }
    active.sort_by(layer_order);

    let max_source_width = width.max(height).clamp(160, 3840) & !1;
    let null = Value::Null;
    let mut frames = Vec::with_capacity(active.len());
    let mut skipped = 0usize;
    for clip in &active {
        let Some(path) = clip.extra.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()) else {
            if lenient { skipped += 1; continue; }
            return Err(format!("Clip '{}' has no source path", clip.label));
        };
        let source_offset = offset(clip).max(0.0);
        let source_time = match context.get(&clip.id) {
            Some(d) if at < clip.start => preroll_source_time(source_offset, *d, at - (clip.start - d)),
            Some(d) => postroll_source_offset(source_offset, *d) + (at - clip.start).max(0.0),
            None => source_offset + (at - clip.start).max(0.0),
        };
        let props = snap.props.get(&clip.id).unwrap_or(&null);
        let keyframes = snap.keyframes.get(&clip.id).unwrap_or(&null);
        let t_in = incoming.get(&clip.id).map(|(k, d)| (k.as_str(), ((at - (clip.start - d)) / d.max(1e-9)) as f32));
        let t_out = outgoing.get(&clip.id).map(|(k, d)| (k.as_str(), ((at - (clip.end() - d)) / d.max(1e-9)) as f32));
        let uniforms = LayerUniforms::from_props_with_keyframes_and_transitions(props, at, keyframes, t_in, t_out);
        let scale = uniforms.geo0[0].max(uniforms.geo0[1]).clamp(0.01, 10.0);
        let layer_width = ((max_source_width as f32 * scale).ceil() as u32).clamp(160, max_source_width);
        let still = is_still(path);
        let decoded = if still { pool.still_frame(path, layer_width) } else { pool.frame_at(&clip.id, path, source_time, layer_width, false) };
        match decoded {
            Ok(f) => {
                let key = if still { format!("still:{path}:{}x{}", f.width, f.height) }
                          else { format!("{path}:{}:{}x{}", f.pts_seconds.to_bits(), f.width, f.height) };
                frames.push((key, f, uniforms));
            }
            Err(_) if lenient => skipped += 1,
            Err(e) => return Err(e),
        }
    }

    Ok((frames, skipped))
}
