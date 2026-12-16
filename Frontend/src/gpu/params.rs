//! Maps a clip's `props` JSON onto the shared WGPU shader uniform block.
//!
//! The property tree is the one the C inspector writes (`props.transform.*`,
//! `props.colors.*`, `props.effects.*`). Preview and export both build these
//! same uniforms and pass them through the same WGPU shader, so visual controls
//! are mapped here once. `filters.rs` remains responsible for audio filters;
//! active preview and final-export rendering do not use FFmpeg video filters.
//!
//! Layout rule: scalar parameter slots are `[f32; 4]`; the HSL mixer is nine
//! consecutive vec4 slots. This matches the WGSL uniform layout exactly.
use serde_json::Value;

const MASK_MAX_POINTS: usize = 256;

/// Colour/effect-only values used to preserve a clip's own appearance outside
/// a masked adjustment layer. This is intentionally smaller than LayerUniforms:
/// transforms and clip alpha masks remain owned by the original clip.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GradeParams {
    pub light: [f32; 4],
    pub bal_s: [f32; 4],
    pub bal_m: [f32; 4],
    pub bal_h: [f32; 4],
    pub hsl: [[f32; 4]; 9],
    pub fx0: [f32; 4],
    pub fx1: [f32; 4],
    pub fx2: [f32; 4],
    pub fx3: [f32; 4],
    pub fx4: [f32; 4],
    pub fx5: [f32; 4],
    pub fx6: [f32; 4],
    pub fx7: [f32; 4],
    pub fx8: [f32; 4],
    pub fx9: [f32; 4],
    pub tone0: [f32; 4],
    pub tone1: [f32; 4],
    pub fx10: [f32; 4],
    pub fx11: [f32; 4],
    pub fx12: [f32; 4],
}

impl GradeParams {
    fn neutral() -> Self {
        Self {
            light: [0.0, 1.0, 1.0, 0.0],
            bal_s: [0.0; 4], bal_m: [0.0; 4], bal_h: [0.0; 4],
            hsl: [[0.0; 4]; 9],
            fx0: [0.0, 2.5, 0.0, 0.0],
            fx1: [0.0, 0.0, 0.55, 0.5],
            fx2: [1.0, 0.0, 1.0, 0.0],
            fx3: [0.0, 0.0, 0.0, 1.0],
            fx4: [0.0, 0.0, 1.0, 0.0],
            fx5: [0.0; 4],
            fx6: [0.0, 1.0, 0.0, 0.5],
            fx7: [0.0, 0.0, 0.0, 0.5],
            fx8: [0.0; 4], fx9: [0.0; 4],
            tone0: [0.0; 4], tone1: [0.0; 4],
            fx10: [0.0; 4], fx11: [0.0; 4], fx12: [0.0; 4],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LayerUniforms {
    pub size: [f32; 4],  // src_w, src_h, target_w, target_h (filled by the renderer)
    pub geo0: [f32; 4],  // scale_x, scale_y, rotation_rad, opacity
    pub geo1: [f32; 4],  // pos_x, pos_y (fractions of target), mirror, time_sec
    pub crop: [f32; 4],  // left, right, top, bottom
    pub transition: [f32; 4], // axis_x, axis_y, progress, kind (0 none, 1 crossfade, 2 wipe, 3 iris, 4 slide, 5 dip-in, 6 zoom, 7 spin, 8 blur, 9 checker, 10 dip-out)
    pub distort: [f32; 4], // top-left, top-right, bottom-right, bottom-left
    pub light: [f32; 4], // brightness, contrast, saturation, vibrance
    pub bal_s: [f32; 4],
    pub bal_m: [f32; 4],
    pub bal_h: [f32; 4],
    pub hsl: [[f32; 4]; 9], // all + eight independent hue bands: hue_deg, sat, lightness, reserved
    pub fx0: [f32; 4],   // sharpen_amount, sharpen_radius_px, blur_value, blur_mode
    pub fx1: [f32; 4],   // blur_angle, vignette_amount, vignette_mid, vignette_feather
    pub fx2: [f32; 4],   // vignette_aspect, blend_mode_index, reserved, chroma_px
    pub fx3: [f32; 4],   // chroma_angle, colour_balance_active, reserved, reserved
    pub fx4: [f32; 4],   // pixelate_px, posterize_levels, posterize_blend, unused
    pub fx5: [f32; 4],   // hsl_active, basic_grade_active, scan_spacing, scan_amount
    pub fx6: [f32; 4],   // reserved, reserved, halftone_size, halftone_contrast
    pub fx7: [f32; 4],   // halftone_angle, burn_amount, burn_warmth, burn_spread
    pub fx8: [f32; 4],   // burn_flicker, leak_amount, leak_warmth, leak_position
    pub fx9: [f32; 4],   // sine_wave_amplitude_px, frequency_cycles, speed_hz, reserved
    pub tone0: [f32; 4], // exposure_ev, brightness_add, shadows, highlights
    pub tone1: [f32; 4], // blacks, whites, reserved, reserved
    pub fx10: [f32; 4],  // grain_amount, grain_size_px, roughness, reserved
    pub fx11: [f32; 4],  // crt_amount, scan_spacing_px, curvature, tint_hue_degrees
    pub fx12: [f32; 4],  // halation_amount, blur_radius_px, highlight_threshold, warmth
    pub levels: [f32; 4], // black, white (0..1), gamma, active
    pub curves: [[f32; 4]; 36], // rgb, red, green, blue: 33 samples of each curve over x = 0..1 (nine vec4 per channel)
    pub mask0: [f32; 4], // clip alpha mask: enabled, point_count
    pub mask_points: [[f32; 4]; MASK_MAX_POINTS], // clip-local polygon vertices (xy)
    pub adjustment_mask0: [f32; 4], // effect-only mask: enabled, point_count
    pub adjustment_mask_points: [[f32; 4]; MASK_MAX_POINTS], // composition-normalized polygon
    pub base_grade: GradeParams, // clip grade before adjustment-layer properties are merged
}

fn n(value: &Value, key: &str, fallback: f64) -> f64 {
    value[key].as_f64().filter(|v| v.is_finite()).unwrap_or(fallback)
}
fn on(effects: &Value, key: &str) -> bool {
    effects[key]["enabled"].as_bool().unwrap_or(false)
}
fn flag(value: bool) -> f32 {
    if value { 1.0 } else { 0.0 }
}

fn populate_polygon_mask(mask: &Value, mask0: &mut [f32; 4], points_out: &mut [[f32; 4]; MASK_MAX_POINTS]) {
    *mask0 = [0.0; 4];
    *points_out = [[0.0; 4]; MASK_MAX_POINTS];
    if !mask["enabled"].as_bool().unwrap_or(false) { return; }
    let Some(points) = mask["points"].as_array() else { return; };
    let count = points.len().min(MASK_MAX_POINTS);
    if count < 3 { return; }

    for (index, point) in points.iter().take(count).enumerate() {
        let Some(x) = point.get(0).and_then(Value::as_f64) else { return; };
        let Some(y) = point.get(1).and_then(Value::as_f64) else { return; };
        if !x.is_finite() || !y.is_finite() || !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
            return;
        }
        points_out[index] = [x as f32, y as f32, 0.0, 0.0];
    }
    *mask0 = [1.0, count as f32, 0.0, 0.0];
}

pub(crate) fn resolve_keyframed_props(props: &Value, keyframes: &Value, time: f64) -> Value {
    const FIELDS: [(&str, &[&str]); 6] = [
        ("x", &["transform", "position", "x"]),
        ("y", &["transform", "position", "y"]),
        ("scaleW", &["transform", "scale", "w"]),
        ("scaleH", &["transform", "scale", "h"]),
        ("rotation", &["transform", "rotation"]),
        ("opacity", &["transform", "opacity"]),
    ];
    let Some(frames) = keyframes.as_array().filter(|items| !items.is_empty()) else { return props.clone(); };
    let mut resolved = if props.is_object() { props.clone() } else { serde_json::json!({}) };
    for (field, path) in FIELDS {
        let mut points: Vec<(f64, f64)> = frames.iter().filter_map(|frame| {
            let at = frame["time"].as_f64().filter(|v| v.is_finite())?;
            let value = frame["values"][field].as_f64().filter(|v| v.is_finite())?;
            // Older Stella builds stored opacity as a 0..1 fraction; current
            // keyframes store the inspector's 0..100 percentage value.
            let value = if field == "opacity" && value > 0.0 && value <= 1.0 { value * 100.0 } else { value };
            Some((at, value))
        }).collect();
        if points.is_empty() { continue; }
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        let value = if time <= points[0].0 {
            points[0].1
        } else if time >= points[points.len() - 1].0 {
            points[points.len() - 1].1
        } else {
            let right = points.partition_point(|point| point.0 < time).min(points.len() - 1);
            let (t0, v0) = points[right - 1];
            let (t1, v1) = points[right];
            let amount = ((time - t0) / (t1 - t0).max(1e-9)).clamp(0.0, 1.0);
            let curve = frames.iter().find(|frame| (frame["time"].as_f64().unwrap_or(f64::NAN) - t0).abs() < 1e-7)
                .and_then(|frame| frame["curve"].as_array()).filter(|values| values.len() == 4);
            let eased = if let Some(values) = curve {
                let x1 = values[0].as_f64().unwrap_or(0.42).clamp(0.0, 1.0);
                let y1 = values[1].as_f64().unwrap_or(0.0).clamp(-1.0, 2.0);
                let x2 = values[2].as_f64().unwrap_or(0.58).clamp(0.0, 1.0);
                let y2 = values[3].as_f64().unwrap_or(1.0).clamp(-1.0, 2.0);
                let bezier = |a: f64, b: f64, t: f64| 3.0*(1.0-t)*(1.0-t)*t*a + 3.0*(1.0-t)*t*t*b + t*t*t;
                let (mut lo, mut hi) = (0.0, 1.0);
                for _ in 0..18 { let mid = (lo + hi) * 0.5; if bezier(x1, x2, mid) < amount { lo = mid; } else { hi = mid; } }
                bezier(y1, y2, (lo + hi) * 0.5)
            } else { amount };
            v0 + (v1 - v0) * eased
        };
        let mut cursor = &mut resolved;
        for key in &path[..path.len() - 1] {
            if !cursor[*key].is_object() { cursor[*key] = serde_json::json!({}); }
            cursor = &mut cursor[*key];
        }
        cursor[path[path.len() - 1]] = serde_json::json!(value);
    }

    /* Inspector edits from Color, Effects, Crop/Distort, and other numeric
       controls share the same keyframe timing/curve data without expanding
       the compact six-channel transform format used by older projects. */
    let mut property_paths = Vec::<String>::new();
    for frame in frames {
        let Some(properties) = frame["properties"].as_array() else { continue; };
        for property in properties {
            let Some(path) = property["path"].as_str() else { continue; };
            let path = path.strip_prefix("props.").unwrap_or(path);
            if path.is_empty() || path.split('.').any(|part| part.is_empty()) ||
                property_paths.iter().any(|existing| existing.as_str() == path) { continue; }
            property_paths.push(path.to_owned());
        }
    }
    for path in property_paths {
        let mut points: Vec<(f64, f64)> = frames.iter().filter_map(|frame| {
            let at = frame["time"].as_f64().filter(|value| value.is_finite())?;
            let property = frame["properties"].as_array()?.iter()
                .find(|property| property["path"].as_str().is_some_and(|candidate|
                    candidate.strip_prefix("props.").unwrap_or(candidate) == path.as_str()))?;
            let value = property["value"].as_f64().filter(|value| value.is_finite())?;
            Some((at, value))
        }).collect();
        if points.is_empty() { continue; }
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        let parts: Vec<&str> = path.split('.').collect();
        if parts.is_empty() || parts.iter().any(|part| part.is_empty()) { continue; }
        let mut original = &resolved;
        for part in &parts { original = &original[*part]; }
        let is_boolean = original.is_boolean() || path.ends_with(".enabled") || matches!(path.as_str(),
            "text.bold" | "text.italic" | "text.underline" | "text.outline" |
            "text.shadow" | "text.background" | "text.autoFit");
        let is_discrete = is_boolean || matches!(path.as_str(), "text.color" | "text.align" | "text.fontFamily");
        let value = if is_discrete {
            if time <= points[0].0 { points[0].1 }
            else { points.iter().rev().find(|point| point.0 <= time).unwrap_or(&points[0]).1 }
        } else if time <= points[0].0 {
            points[0].1
        } else if time >= points[points.len() - 1].0 {
            points[points.len() - 1].1
        } else {
            let right = points.partition_point(|point| point.0 < time).min(points.len() - 1);
            let (t0, v0) = points[right - 1];
            let (t1, v1) = points[right];
            let amount = ((time - t0) / (t1 - t0).max(1e-9)).clamp(0.0, 1.0);
            // Candela: each property has its own easing, so only look at frames
            // that actually carry this property at the segment's start time.
            let curve = frames.iter().find(|frame|
                (frame["time"].as_f64().unwrap_or(f64::NAN) - t0).abs() < 1e-7
                    && frame["properties"].as_array().is_some_and(|properties| properties.iter().any(|property|
                        property["path"].as_str().is_some_and(|candidate|
                            candidate.strip_prefix("props.").unwrap_or(candidate) == path.as_str()))))
                .and_then(|frame| frame["curve"].as_array()).filter(|values| values.len() == 4);
            let eased = if let Some(values) = curve {
                let x1 = values[0].as_f64().unwrap_or(0.42).clamp(0.0, 1.0);
                let y1 = values[1].as_f64().unwrap_or(0.0).clamp(-1.0, 2.0);
                let x2 = values[2].as_f64().unwrap_or(0.58).clamp(0.0, 1.0);
                let y2 = values[3].as_f64().unwrap_or(1.0).clamp(-1.0, 2.0);
                let bezier = |a: f64, b: f64, t: f64| 3.0*(1.0-t)*(1.0-t)*t*a + 3.0*(1.0-t)*t*t*b + t*t*t;
                let (mut lo, mut hi) = (0.0, 1.0);
                for _ in 0..18 { let mid = (lo + hi) * 0.5; if bezier(x1, x2, mid) < amount { lo = mid; } else { hi = mid; } }
                bezier(y1, y2, (lo + hi) * 0.5)
            } else { amount };
            v0 + (v1 - v0) * eased
        };
        let mut cursor = &mut resolved;
        for part in &parts[..parts.len() - 1] {
            if !cursor[*part].is_object() { cursor[*part] = serde_json::json!({}); }
            cursor = &mut cursor[*part];
        }
        cursor[parts[parts.len() - 1]] = if is_boolean { serde_json::json!(value >= 0.5) } else { serde_json::json!(value) };
    }
    resolved
}

/// Samples a monotone cubic (Fritsch-Carlson) through `points` at 33 evenly spaced x values.
/// Fewer than two points give the identity curve.
pub fn curve_samples(points: &[(f64, f64)]) -> [f32; 33] {
    let mut pts: Vec<(f64, f64)> = points.iter().map(|&(x, y)| (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))).collect();
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    pts.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-4);
    let mut out = [0.0_f32; 33];
    if pts.len() < 2 {
        for (i, o) in out.iter_mut().enumerate() { *o = i as f32 / 32.0; }
        return out;
    }
    let n = pts.len();
    let d: Vec<f64> = (0..n - 1).map(|i| (pts[i + 1].1 - pts[i].1) / (pts[i + 1].0 - pts[i].0)).collect();
    let mut m = vec![0.0_f64; n];
    m[0] = d[0];
    m[n - 1] = d[n - 2];
    for i in 1..n - 1 { m[i] = if d[i - 1] * d[i] <= 0.0 { 0.0 } else { (d[i - 1] + d[i]) / 2.0 }; }
    for i in 0..n - 1 {
        if d[i].abs() < 1e-12 { m[i] = 0.0; m[i + 1] = 0.0; continue; }
        let (a, b) = (m[i] / d[i], m[i + 1] / d[i]);
        let s = a * a + b * b;
        if s > 9.0 { let t = 3.0 / s.sqrt(); m[i] = t * a * d[i]; m[i + 1] = t * b * d[i]; }
    }
    for (k, o) in out.iter_mut().enumerate() {
        let x = k as f64 / 32.0;
        let seg = pts.windows(2).position(|w| x <= w[1].0).unwrap_or(n - 2);
        let ((x0, y0), (x1, y1)) = (pts[seg], pts[seg + 1]);
        let h = x1 - x0;
        let t = ((x - x0) / h).clamp(0.0, 1.0);
        let (t2, t3) = (t * t, t * t * t);
        let y = (2.0 * t3 - 3.0 * t2 + 1.0) * y0 + (t3 - 2.0 * t2 + t) * h * m[seg]
            + (-2.0 * t3 + 3.0 * t2) * y1 + (t3 - t2) * h * m[seg + 1];
        *o = y.clamp(0.0, 1.0) as f32;
    }
    out
}

impl LayerUniforms {
    /// A layer that renders exactly like the old fit-and-blend shader.
    pub fn identity() -> Self {
        Self {
            size: [1.0, 1.0, 1.0, 1.0],
            geo0: [1.0, 1.0, 0.0, 1.0],
            geo1: [0.0, 0.0, 0.0, 0.0],
            crop: [0.0, 0.0, 0.0, 0.0],
            transition: [1.0, 0.0, 1.0, 0.0],
            distort: [0.0; 4],
            light: [0.0, 1.0, 1.0, 0.0],
            bal_s: [0.0; 4],
            bal_m: [0.0; 4],
            bal_h: [0.0; 4],
            hsl: [[0.0; 4]; 9],
            fx0: [0.0, 2.5, 0.0, 0.0],
            fx1: [0.0, 0.0, 0.55, 0.5],
            fx2: [1.0, 0.0, 1.0, 0.0],
            fx3: [0.0, 0.0, 0.0, 1.0],
            fx4: [0.0, 0.0, 1.0, 0.0],
            fx5: [0.0; 4],
            fx6: [0.0, 1.0, 0.0, 0.5],
            fx7: [0.0, 0.0, 0.0, 0.5],
            fx8: [0.0, 0.0, 0.0, 0.0],
            fx9: [0.0; 4],
            tone0: [0.0, 0.0, 0.0, 0.0],
            tone1: [0.0; 4],
            fx10: [0.0; 4],
            fx11: [0.0; 4],
            fx12: [0.0; 4],
            levels: [0.0, 1.0, 1.0, 0.0],
            curves: [[0.0; 4]; 36],
            mask0: [0.0; 4],
            mask_points: [[0.0; 4]; MASK_MAX_POINTS],
            adjustment_mask0: [0.0; 4],
            adjustment_mask_points: [[0.0; 4]; MASK_MAX_POINTS],
            base_grade: GradeParams::neutral(),
        }
    }

    #[cfg(test)]
    pub fn opacity(&self) -> f32 {
        self.geo0[3]
    }

    pub fn with_sizes(mut self, src_w: u32, src_h: u32, target_w: u32, target_h: u32) -> Self {
        self.size = [src_w as f32, src_h as f32, target_w as f32, target_h as f32];
        self
    }

    /// `props` is `clip.extra["props"]` (or `Value::Null`); `time` is timeline seconds.
    pub fn from_props(props: &Value, time: f64) -> Self {
        Self::from_props_with_transition(props, time, None)
    }

    /// Resolves transform keyframes before mapping the normal property tree to
    /// uniforms. Keyframe times are absolute timeline seconds and values use
    /// x, y, scaleW, scaleH, rotation (degrees), and opacity (percent).
    #[cfg(test)]
    pub fn from_props_with_keyframes(props: &Value, time: f64, keyframes: &Value) -> Self {
        Self::from_props_with_keyframes_and_transition(props, time, keyframes, None)
    }

    /// Resolves keyframes and applies an incoming transition in the same GPU
    /// uniform update. This keeps transition playback on the native compositor.
    #[cfg(test)]
    pub fn from_props_with_keyframes_and_transition(
        props: &Value,
        time: f64,
        keyframes: &Value,
        transition_in: Option<(&str, f32)>,
    ) -> Self {
        Self::from_props_with_keyframes_and_transitions(props, time, keyframes, transition_in, None)
    }

    /// Resolves keyframes and applies incoming and outgoing transition state in
    /// one uniform update. Outgoing state is currently used for dip-to-black.
    pub fn from_props_with_keyframes_and_transitions(
        props: &Value,
        time: f64,
        keyframes: &Value,
        transition_in: Option<(&str, f32)>,
        transition_out: Option<(&str, f32)>,
    ) -> Self {
        let resolved = resolve_keyframed_props(props, keyframes, time);
        Self::from_props_with_transitions(&resolved, time, transition_in, transition_out)
    }

    /// Builds uniforms for a clip affected by a masked adjustment layer. The
    /// normal clip grade is retained separately so pixels outside the adjustment
    /// polygon keep all of the clip's own colour/effect settings.
    #[cfg(test)]
    pub fn from_props_with_keyframes_and_transitions_and_adjustment_mask(
        props: &Value,
        base_props: &Value,
        adjustment_mask: &Value,
        time: f64,
        keyframes: &Value,
        transition_in: Option<(&str, f32)>,
        transition_out: Option<(&str, f32)>,
    ) -> Self {
        let resolved = resolve_keyframed_props(props, keyframes, time);
        let mut uniforms = Self::from_props_with_transitions(&resolved, time, transition_in, transition_out);
        populate_polygon_mask(
            adjustment_mask,
            &mut uniforms.adjustment_mask0,
            &mut uniforms.adjustment_mask_points,
        );
        // Normal clips keep the fast path: only parse a second grade when a
        // valid adjustment polygon actually needs a base image to blend against.
        if uniforms.adjustment_mask0[0] > 0.5 {
            let base_resolved = resolve_keyframed_props(base_props, keyframes, time);
            let base_uniforms = Self::from_props_with_transitions(&base_resolved, time, transition_in, transition_out);
            uniforms.base_grade = base_uniforms.grade_params();
        }
        uniforms
    }

    #[cfg(test)]
    fn grade_params(&self) -> GradeParams {
        GradeParams {
            light: self.light,
            bal_s: self.bal_s,
            bal_m: self.bal_m,
            bal_h: self.bal_h,
            hsl: self.hsl,
            fx0: self.fx0, fx1: self.fx1, fx2: self.fx2, fx3: self.fx3,
            fx4: self.fx4, fx5: self.fx5, fx6: self.fx6, fx7: self.fx7,
            fx8: self.fx8, fx9: self.fx9,
            tone0: self.tone0, tone1: self.tone1,
            fx10: self.fx10, fx11: self.fx11, fx12: self.fx12,
        }
    }

    /// Maps the active incoming transition along with the clip's visual properties.
    pub fn from_props_with_transition(
        props: &Value,
        time: f64,
        transition_in: Option<(&str, f32)>,
    ) -> Self {
        Self::from_props_with_transitions(props, time, transition_in, None)
    }

    /// Maps both sides of a transition. Kind 10 is an outgoing dip-to-black;
    /// it remains opaque while its RGB values are driven to black.
    pub fn from_props_with_transitions(
        props: &Value,
        time: f64,
        transition_in: Option<(&str, f32)>,
        transition_out: Option<(&str, f32)>,
    ) -> Self {
        let mut u = Self::identity();
        let transform = &props["transform"];
        let effects = &props["effects"];
        let colors = &props["colors"];
        let light = &colors["light"];
        let color = &colors["color"];
        let detail = &colors["detail"];

        let preset = effects["preset"]["id"].as_str().unwrap_or("none");
        let preset_intensity = (n(&effects["preset"], "intensity", 100.0) / 100.0).clamp(0.0, 1.0);

        // ------------------------------------------------------------ transform
        // Text PNGs are stored cropped to their editable text frame. Their
        // local layout transform is separate from the clip Transform tab, so
        // editing text never overwrites user-authored clip transforms.
        let text_layout = &props["text"]["layout"];
        let layout_scale_w = (n(&text_layout["scale"], "w", 100.0) / 100.0).clamp(0.01, 10.0);
        let layout_scale_h = (n(&text_layout["scale"], "h", 100.0) / 100.0).clamp(0.01, 10.0);
        let scale_w = (n(&transform["scale"], "w", 100.0) / 100.0 * layout_scale_w).clamp(0.01, 10.0);
        let scale_h = (n(&transform["scale"], "h", 100.0) / 100.0 * layout_scale_h).clamp(0.01, 10.0);
        let rotation = n(transform, "rotation", 0.0).to_radians();
        let opacity = (n(transform, "opacity", 100.0) / 100.0).clamp(0.0, 1.0);
        u.geo0 = [scale_w as f32, scale_h as f32, rotation as f32, opacity as f32];

        // Both local text-frame placement and the clip Transform position are
        // reference-pixel offsets from the composition centre.
        let mut pos_x = n(&transform["position"], "x", 0.0)
            + n(&text_layout["position"], "x", 0.0);
        let mut pos_y = n(&transform["position"], "y", 0.0)
            + n(&text_layout["position"], "y", 0.0);
        if on(effects, "shake") {
            let shake = &effects["shake"];
            let amount = n(shake, "amount", 18.0) * 0.18;
            let freq = (n(shake, "frequency", 8.0) * (1.0 - n(shake, "smoothness", 35.0) / 120.0)).max(0.5);
            let phase = std::f64::consts::TAU * time * freq;
            pos_x += phase.sin() * amount;
            pos_y += phase.cos() * amount;
        }
        u.geo1 = [(pos_x / 1920.0) as f32, (pos_y / 1080.0) as f32, flag(on(effects, "mirror")), time as f32];

        let crop = &transform["crop"];
        u.crop = [
            (n(crop, "left", 0.0) / 1920.0).clamp(0.0, 0.45) as f32,
            (n(crop, "right", 0.0) / 1920.0).clamp(0.0, 0.45) as f32,
            (n(crop, "top", 0.0) / 1080.0).clamp(0.0, 0.45) as f32,
            (n(crop, "bottom", 0.0) / 1080.0).clamp(0.0, 0.45) as f32,
        ];

        let distort = &transform["distort"];
        u.distort = [
            n(distort, "tl", 0.0).clamp(-540.0, 540.0) as f32,
            n(distort, "tr", 0.0).clamp(-540.0, 540.0) as f32,
            n(distort, "br", 0.0).clamp(-540.0, 540.0) as f32,
            n(distort, "bl", 0.0).clamp(-540.0, 540.0) as f32,
        ];

        if let Some((kind, progress)) = transition_in {
            // Generic Wipe / Slide store an explicit angle as `wipe@degrees`.
            // Named legacy directions remain supported for existing projects.
            let (kind_name, angle_override) = kind.split_once('@')
                .and_then(|(name, angle)| angle.parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| (name, Some(v))))
                .unwrap_or((kind, None));
            let transition_kind = match kind_name {
                "fade" | "crossfade" | "dissolve" => 1.0,
                "wipe" | "wipeleft" | "wiperight" | "wipeup" | "wipedown"
                | "diagtl" | "diagtr" | "diagbl" | "diagbr" => 2.0,
                "iris" | "circleopen" | "circleclose" | "radial" => 3.0,
                "slide" | "slideleft" | "slideright" | "slideup" | "slidedown" => 4.0,
                "dip" | "fadeblack" => 5.0,
                "zoom" | "zoomin" => 6.0,
                "spin" => 7.0,
                "blur" | "hblur" => 8.0,
                "checker" | "pixelize" => 9.0,
                "push" | "pushleft" => 11.0,
                "flash" | "whiteflash" => 13.0,
                _ => 1.0,
            };
            let axis = if let Some(degrees) = angle_override {
                let radians = degrees.to_radians();
                [radians.cos(), radians.sin()]
            } else { match kind_name {
                "wipeup" | "slideup" => [0.0, 1.0],
                "wipedown" | "slidedown" => [0.0, -1.0],
                "wiperight" | "slideright" => [-1.0, 0.0],
                "diagtl" => [1.0, 1.0],
                "diagtr" => [-1.0, 1.0],
                "diagbl" => [1.0, -1.0],
                "diagbr" => [-1.0, -1.0],
                _ => [1.0, 0.0],
            }};
            u.transition = [axis[0], axis[1], progress.clamp(0.0, 1.0), transition_kind];
        } else if let Some((kind, progress)) = transition_out {
            let transition_kind = match kind {
                "dip" => 10.0,
                "push" | "pushleft" => 12.0,
                _ => 0.0,
            };
            if transition_kind > 0.0 {
                u.transition = [1.0, 0.0, progress.clamp(0.0, 1.0), transition_kind];
            }
        }

        // ---------------------------------------------------------------- light
        // Exposure is stored in the inspector's -100..100 range. Convert it
        // to +/-4 photographic stops instead of adding it directly to RGB;
        // the previous additive mapping made a value of +1 add 0.5 to every
        // channel and clipped most footage to white.
        let exposure_ev = (n(light, "exposure", 0.0) / 25.0).clamp(-4.0, 4.0);
        let mut brightness = (n(light, "brightness", 0.0) / 100.0 * 0.25).clamp(-0.25, 0.25);
        let mut contrast = (2.0_f64.powf((n(light, "contrast", 0.0) / 100.0
            + n(detail, "clarity", 0.0) / 180.0).clamp(-2.0, 2.0))).clamp(0.25, 4.0);
        let mut saturation = (1.0 + n(color, "saturation", 0.0) / 100.0).clamp(0.0, 3.0);
        let vibrance = (n(color, "vibrance", 0.0) / 100.0).clamp(-1.0, 1.0);
        match preset {
            "vivid" => { saturation *= 1.0 + 0.7 * preset_intensity; contrast *= 1.08; }
            "noir" => { saturation *= 1.0 - preset_intensity; contrast *= 1.0 + 0.2 * preset_intensity; brightness -= 0.02 * preset_intensity; }
            "fade" => { contrast *= 1.0 - 0.16 * preset_intensity; brightness += 0.08 * preset_intensity; saturation *= 1.0 - 0.2 * preset_intensity; }
            "cinema" => { contrast *= 1.0 + 0.15 * preset_intensity; saturation *= 1.0 - 0.15 * preset_intensity; }
            "retro" => { contrast *= 1.0 - 0.12 * preset_intensity; saturation *= 1.0 - 0.18 * preset_intensity; brightness += 0.025 * preset_intensity; }
            "teal_orange" => { saturation *= 1.0 + 0.12 * preset_intensity; contrast *= 1.0 + 0.05 * preset_intensity; }
            "sepia" => { saturation *= 1.0 - 0.62 * preset_intensity; }
            "bleach" => { contrast *= 1.0 + 0.30 * preset_intensity; saturation *= 1.0 - 0.55 * preset_intensity; }
            "pastel" => { brightness += 0.045 * preset_intensity; contrast *= 1.0 - 0.12 * preset_intensity; saturation *= 1.0 - 0.10 * preset_intensity; }
            _ => {}
        }
        u.light = [brightness as f32, contrast as f32, saturation as f32, vibrance as f32];
        u.tone0 = [
            exposure_ev as f32,
            brightness as f32,
            (n(light, "shadows", 0.0) / 100.0).clamp(-1.0, 1.0) as f32,
            (n(light, "highlights", 0.0) / 100.0).clamp(-1.0, 1.0) as f32,
        ];
        u.tone1 = [
            (n(light, "blacks", 0.0) / 100.0).clamp(-1.0, 1.0) as f32,
            (n(light, "whites", 0.0) / 100.0).clamp(-1.0, 1.0) as f32,
            0.0, 0.0,
        ];

        // ------------------------------------------------------------------ HSL
        // The selected swatch is inspector UI state only. Every hue band's
        // saved values must reach the renderer at once so changing the active
        // swatch never disables the adjustments made to previous bands.
        for index in 0..9 {
            let hsl_key = index.to_string();
            let hsl = &colors["hsl"][hsl_key.as_str()];
            u.hsl[index] = [
                n(hsl, "hue", 0.0) as f32,
                (n(hsl, "saturation", 0.0) / 100.0).clamp(-1.0, 1.0) as f32,
                (n(hsl, "lightness", 0.0) / 200.0).clamp(-0.5, 0.5) as f32,
                0.0,
            ];
        }

        // ------------------------------------------- colour balance (wheels etc.)
        // Colour wheels only affect their colour bands. Tonal lift/cut for
        // shadows/highlights/blacks/whites is handled independently in the
        // shader, so those sliders no longer masquerade as colour balance.
        let mut balance = [0.0_f64; 9];
        let temperature = (n(color, "temperature", 0.0) / 100.0).clamp(-1.0, 1.0);
        for band in [0usize, 3, 6] {
            balance[band] += temperature;
            balance[band + 2] -= temperature;
        }
        for (key, band) in [("shadows", 0usize), ("tint", 3usize), ("highlights", 6usize)] {
            if let Some(wheel) = colors["grading"][key].as_object() {
                // Luma lifts or lowers the band itself, equally in R, G and B.
                let luma = wheel.get("luma").and_then(Value::as_f64).unwrap_or(0.0) / 100.0 * 0.3;
                if luma.abs() > 1e-6 { for channel in 0..3 { balance[band + channel] += luma; } }
                let amount = wheel.get("amount").and_then(Value::as_f64).unwrap_or(0.0) / 100.0 * 0.3;
                let angle = wheel.get("hue").and_then(Value::as_f64).unwrap_or(0.0).to_radians();
                if amount.abs() > 0.001 {
                    balance[band] += amount * angle.cos();
                    balance[band + 1] += amount * (angle - std::f64::consts::TAU / 3.0).cos();
                    balance[band + 2] += amount * (angle + std::f64::consts::TAU / 3.0).cos();
                }
            }
        }
        match preset {
            "warm" => for band in [0usize, 3, 6] { balance[band] += 0.12 * preset_intensity; balance[band + 2] -= 0.10 * preset_intensity; },
            "cool" => for band in [0usize, 3, 6] { balance[band] -= 0.08 * preset_intensity; balance[band + 2] += 0.12 * preset_intensity; },
            "retro" => for band in [0usize, 3, 6] { balance[band] += 0.045 * preset_intensity; balance[band + 1] += 0.015 * preset_intensity; balance[band + 2] -= 0.035 * preset_intensity; },
            "teal_orange" => {
                balance[0] -= 0.08 * preset_intensity; balance[1] += 0.025 * preset_intensity; balance[2] += 0.15 * preset_intensity;
                balance[3] += 0.025 * preset_intensity; balance[4] += 0.02 * preset_intensity;
                balance[6] += 0.14 * preset_intensity; balance[7] += 0.055 * preset_intensity; balance[8] -= 0.075 * preset_intensity;
            }
            "sepia" => for band in [0usize, 3, 6] { balance[band] += 0.18 * preset_intensity; balance[band + 1] += 0.065 * preset_intensity; balance[band + 2] -= 0.14 * preset_intensity; },
            "bleach" => { balance[6] += 0.035 * preset_intensity; balance[8] -= 0.025 * preset_intensity; },
            _ => {}
        }
        for value in &mut balance { *value = value.clamp(-1.0, 1.0); }
        u.bal_s = [balance[0] as f32, balance[1] as f32, balance[2] as f32, 0.0];
        u.bal_m = [balance[3] as f32, balance[4] as f32, balance[5] as f32, 0.0];
        u.bal_h = [balance[6] as f32, balance[7] as f32, balance[8] as f32, 0.0];

        // -------------------------------------------------------------- sharpen
        let mut sharpen = (n(detail, "sharpness", 0.0) / 100.0).clamp(0.0, 1.0);
        let mut sharpen_radius = 2.5;
        if on(effects, "sharpen") {
            let s = &effects["sharpen"];
            let radius = (n(s, "radius", 5.0).round() as i32).clamp(3, 23) | 1;
            let threshold = 1.0 - n(s, "threshold", 10.0).clamp(0.0, 100.0) / 125.0;
            sharpen += n(s, "amount", 45.0) / 100.0 * threshold;
            sharpen_radius = radius as f64 * 0.5;
        }

        // ----------------------------------------------------------------- blur
        let mut blur_mode = 0.0_f64;
        let mut blur_value = 0.0_f64;
        let mut blur_angle = 0.0_f64;
        if on(effects, "blur") {
            let b = &effects["blur"];
            let amount = n(b, "amount", 0.0).clamp(0.0, 100.0);
            let mode = b["mode"].as_str().unwrap_or("gaussian");
            match mode {
                "motion" => { blur_mode = 2.0; blur_value = amount * 0.12; blur_angle = n(b, "angle", 0.0).to_radians(); }
                "zoom" => { blur_mode = 3.0; blur_value = amount / 100.0 * 0.12; }
                _ => { blur_mode = 1.0; blur_value = (amount * 0.08).max(0.1); }
            }
        }
        u.fx0 = [sharpen.min(3.0) as f32, sharpen_radius as f32, blur_value as f32, blur_mode as f32];

        // ------------------------------------------------------------- vignette
        let mut vig_amount = n(detail, "vignette", 0.0) / 100.0 * 0.8;
        let (mut vig_mid, mut vig_feather, mut vig_aspect) = (0.55_f64, 0.5_f64, 1.0_f64);
        if on(effects, "vignette") {
            let v = &effects["vignette"];
            vig_amount += n(v, "amount", 0.0) / 100.0;
            vig_mid = (n(v, "midpoint", 50.0) / 100.0).clamp(0.0, 1.0);
            vig_feather = (n(v, "feather", 50.0) / 100.0).clamp(0.01, 1.0);
            vig_aspect = (1.0 + n(v, "roundness", 0.0) / 100.0 * 0.8).clamp(0.2, 2.0);
        }
        u.fx1 = [blur_angle as f32, vig_amount.clamp(-1.0, 1.0) as f32, vig_mid as f32, vig_feather as f32];

        // ------------------------------------------------------------- chromatic
        let mut chroma_px = 0.0_f64;
        let mut chroma_angle = 0.0_f64;
        if on(effects, "chromatic") {
            chroma_px = n(&effects["chromatic"], "amount", 0.0) * 0.06
                + n(&effects["chromatic"], "offset", 0.0);
            chroma_angle = n(&effects["chromatic"], "angle", 0.0).to_radians();
        }
        let blend_mode = props["blendMode"].as_str().unwrap_or("normal").to_ascii_lowercase();
        let blend_mode_index = match blend_mode.as_str() {
            "multiply" => 1.0,
            "darken" => 2.0,
            "lighten" => 3.0,
            "screen" => 4.0,
            "overlay" => 5.0,
            "softlight" | "soft light" => 6.0,
            "hardlight" | "hard light" => 7.0,
            "difference" => 8.0,
            "exclusion" => 9.0,
            "add" => 10.0,
            "subtract" => 11.0,
            "colordodge" | "color dodge" => 12.0,
            "colorburn" | "color burn" => 13.0,
            "lineardodge" | "linear dodge" => 14.0,
            "linearburn" | "linear burn" => 15.0,
            _ => 0.0,
        };
        u.fx2 = [vig_aspect as f32, blend_mode_index, 1.0, chroma_px as f32];

        u.fx3 = [chroma_angle as f32, 0.0, 0.0, 1.0];

        // ------------------------------------------------- pixelate / posterize
        let mut pixelate = 0.0_f64;
        if on(effects, "pixelate") {
            let p = &effects["pixelate"];
            pixelate = (n(p, "size", 12.0) * n(p, "blend", 100.0) / 100.0).clamp(1.0, 80.0);
        }
        let (mut post_levels, mut post_blend) = (0.0_f64, 1.0_f64);
        if on(effects, "posterize") {
            let p = &effects["posterize"];
            let blend = n(p, "blend", 100.0).clamp(0.0, 100.0) / 100.0;
            if blend > 0.0 {
                post_levels = n(p, "levels", 6.0).clamp(2.0, 16.0);
                post_blend = blend;
            }
        }
        u.fx4 = [pixelate as f32, post_levels as f32, post_blend as f32, 0.0];

        // -------------------------------------------------------- scanlines
        let (mut scan_spacing, mut scan_amount) = (0.0_f64, 0.0_f64);
        if on(effects, "scanlines") {
            let s = &effects["scanlines"];
            scan_spacing = n(s, "spacing", 4.0).max(1.0);
            scan_amount = (n(s, "amount", 32.0) / 100.0).clamp(0.0, 1.0);
        }
        u.fx5 = [0.0, 0.0, scan_spacing as f32, scan_amount as f32];

        // ------------------------------------------------------ halftone
        let (mut half_size, mut half_contrast, mut half_angle) = (0.0_f64, 0.5_f64, 0.0_f64);
        if on(effects, "halftone") {
            let h = &effects["halftone"];
            half_size = n(h, "size", 5.0).clamp(1.0, 24.0) * 2.0;
            half_angle = n(h, "angle", 45.0).to_radians();
            half_contrast = n(h, "contrast", 48.0).clamp(0.0, 100.0) / 100.0;
        }
        let half_roundness = if on(effects, "halftone") {
            (n(&effects["halftone"], "roundness", 100.0) / 100.0).clamp(0.0, 1.0)
        } else { 0.0 };
        u.fx6 = [half_roundness as f32, 1.0, half_size as f32, half_contrast as f32];

        // ---------------------------------------------------- CRT / halation
        if on(effects, "crt") {
            let crt = &effects["crt"];
            u.fx11 = [
                (n(crt, "amount", 70.0).clamp(0.0, 100.0) / 100.0) as f32,
                n(crt, "spacing", 3.0).clamp(1.0, 24.0) as f32,
                (n(crt, "curvature", 25.0).clamp(0.0, 100.0) / 100.0) as f32,
                n(crt, "hue", 255.0).rem_euclid(360.0) as f32,
            ];
        }
        if on(effects, "halation") {
            let halation = &effects["halation"];
            u.fx12 = [
                (n(halation, "amount", 38.0).clamp(0.0, 100.0) / 100.0 * 0.9) as f32,
                n(halation, "radius", 16.0).clamp(1.0, 64.0) as f32,
                (n(halation, "threshold", 70.0).clamp(0.0, 100.0) / 100.0).clamp(0.05, 0.98) as f32,
                (n(halation, "warmth", 70.0).clamp(0.0, 100.0) / 100.0) as f32,
            ];
        }

        // ------------------------------------------------- film burn / light leak
        let (mut burn_amount, mut burn_warmth, mut burn_spread, mut burn_flicker) = (0.0_f64, 0.0_f64, 0.5_f64, 0.0_f64);
        if on(effects, "filmBurn") {
            let b = &effects["filmBurn"];
            burn_amount = n(b, "amount", 42.0) / 100.0 * 0.34;
            burn_warmth = n(b, "warmth", 70.0) / 100.0;
            burn_spread = (0.12 + n(b, "edge", 38.0) / 100.0 * 0.72).clamp(0.12, 0.84);
            burn_flicker = n(b, "flicker", 12.0) / 100.0 * 0.45;
        }
        u.fx7 = [half_angle as f32, burn_amount as f32, burn_warmth as f32, burn_spread as f32];
        let (mut leak_amount, mut leak_warmth, mut leak_position) = (0.0_f64, 0.0_f64, 0.0_f64);
        if on(effects, "lightLeak") {
            let l = &effects["lightLeak"];
            leak_amount = n(l, "amount", 40.0) / 100.0 * 0.5;
            leak_warmth = n(l, "warmth", 70.0) / 100.0;
            leak_position = n(l, "position", 35.0) / 100.0;
        }
        u.fx8 = [burn_flicker as f32, leak_amount as f32, leak_warmth as f32, leak_position as f32];

        // ------------------------------------------------------------- sine waves
        // Keep the disabled state fully neutral. Frequency/speed defaults only
        // belong to an enabled effect; otherwise they make identity uniforms
        // differ from the no-properties baseline and needlessly exercise shader
        // math on every layer.
        u.fx9 = if on(effects, "sineWaves") {
            let waves = &effects["sineWaves"];
            [
                n(waves, "amount", 12.0).clamp(0.0, 100.0) as f32,
                n(waves, "frequency", 3.5).clamp(1.0, 24.0) as f32,
                n(waves, "speed", 1.2).clamp(0.0, 10.0) as f32,
                0.0,
            ]
        } else {
            [0.0; 4]
        };
        populate_polygon_mask(&props["mask"], &mut u.mask0, &mut u.mask_points);

        u.fx10 = if on(effects, "grain") {
            let grain = &effects["grain"];
            [
                (n(grain, "amount", 35.0).clamp(0.0, 100.0) / 100.0 * 0.16) as f32,
                n(grain, "size", 30.0).clamp(1.0, 100.0) as f32,
                (n(grain, "roughness", 50.0).clamp(0.0, 100.0) / 100.0) as f32,
                0.0,
            ]
        } else {
            [0.0; 4]
        };

        // These reserved uniform slots are per-layer feature flags. The shader
        // uses uniform branches to skip expensive identity operations entirely
        // (notably the eight hue masks/atan2 calls on an untouched clip).
        const EPSILON: f32 = 0.0001;
        let hsl_active = u.hsl.iter().any(|band| band[..3].iter().any(|value| value.abs() > EPSILON));
        let basic_grade_active = u.light[0].abs() > EPSILON
            || (u.light[1] - 1.0).abs() > EPSILON
            || (u.light[2] - 1.0).abs() > EPSILON
            || u.light[3].abs() > EPSILON
            || u.tone0.iter().any(|value| value.abs() > EPSILON)
            || u.tone1[..2].iter().any(|value| value.abs() > EPSILON);
        let balance_active = u.bal_s[..3].iter()
            .chain(u.bal_m[..3].iter())
            .chain(u.bal_h[..3].iter())
            .any(|value| value.abs() > EPSILON);
        // Levels (black / white point and gamma) and per-channel curves.
        let levels = &colors["levels"];
        if levels.is_object() {
            let black = (n(levels, "black", 0.0) / 255.0).clamp(0.0, 0.98);
            let white = (n(levels, "white", 255.0) / 255.0).clamp(black + 0.004, 1.0);
            u.levels = [black as f32, white as f32, n(levels, "gamma", 1.0).clamp(0.1, 3.0) as f32, 1.0];
        }
        let mut curves_active = false;
        let curve_json = &colors["curves"];
        if curve_json.is_object() {
            for (channel, name) in ["master", "red", "green", "blue"].iter().enumerate() {
                let samples = match curve_json[*name].as_array() {
                    Some(points) => {
                        let pts: Vec<(f64, f64)> = points.iter().filter_map(|p| Some((p.get(0)?.as_f64()?, p.get(1)?.as_f64()?))).collect();
                        curves_active |= pts.len() >= 2;
                        curve_samples(&pts)
                    }
                    None => curve_samples(&[]),
                };
                for (k, value) in samples.iter().enumerate() { u.curves[channel * 9 + k / 4][k % 4] = *value; }
            }
        }
        u.fx3[2] = if curves_active { 1.0 } else { 0.0 };
        u.fx5[0] = if hsl_active { 1.0 } else { 0.0 };
        u.fx5[1] = if basic_grade_active { 1.0 } else { 0.0 };
        u.fx3[1] = if balance_active { 1.0 } else { 0.0 };
        u
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn polygon_mask_accepts_up_to_256_points_and_truncates_safely() {
        let points: Vec<Value> = (0..300)
            .map(|index| json!([index as f64 / 300.0, 0.5]))
            .collect();
        let props = json!({
            "mask": { "enabled": true, "points": points }
        });
        let uniforms = LayerUniforms::from_props(&props, 0.0);

        assert_eq!(uniforms.mask0[0], 1.0);
        assert_eq!(uniforms.mask0[1], 256.0);
        assert!((uniforms.mask_points[255][0] - (255.0 / 300.0)).abs() < 1e-6);
        assert_eq!(uniforms.mask_points[255][1], 0.5);
    }

    #[test]
    fn adjustment_mask_keeps_base_grade_and_clip_mask_separate() {
        let base = json!({
            "colors": {"light": {"exposure": 12.0}},
            "mask": {"enabled": false}
        });
        let effective = json!({
            "colors": {"light": {"exposure": 48.0}},
            "mask": {"enabled": false}
        });
        let adjustment_mask = json!({
            "enabled": true,
            "points": [[0.1, 0.2], [0.9, 0.2], [0.5, 0.9]]
        });
        let uniforms = LayerUniforms::from_props_with_keyframes_and_transitions_and_adjustment_mask(
            &effective, &base, &adjustment_mask, 0.0, &Value::Null, None, None
        );
        let base_uniforms = LayerUniforms::from_props(&base, 0.0);

        assert_eq!(uniforms.adjustment_mask0[0], 1.0);
        assert_eq!(uniforms.adjustment_mask0[1], 3.0);
        assert_eq!(uniforms.mask0[0], 0.0, "adjustment mask must not become a clip cut-out");
        assert_eq!(uniforms.base_grade, base_uniforms.grade_params());
        assert_ne!(uniforms.tone0, uniforms.base_grade.tone0);
    }

    #[test]
    fn identity_uniforms_disable_expensive_shader_stages() {
        let u = LayerUniforms::from_props(&Value::Null, 0.0);
        assert_eq!(u.fx5[0], 0.0, "HSL stage should be skipped");
        assert_eq!(u.fx5[1], 0.0, "basic colour grading should be skipped");
        assert_eq!(u.fx3[1], 0.0, "colour balance should be skipped");
    }

    #[test]
    fn shader_fast_path_flags_follow_colour_adjustments() {
        let props = serde_json::json!({
            "colors": {
                "light": {"exposure": 10.0},
                "hsl": {"0": {"hue": 5.0}},
                "color": {"temperature": 15.0}
            }
        });
        let u = LayerUniforms::from_props(&props, 0.0);
        assert_eq!(u.fx5[0], 1.0, "HSL stage should be enabled");
        assert_eq!(u.fx5[1], 1.0, "basic grading stage should be enabled");
        assert_eq!(u.fx3[1], 1.0, "balance stage should be enabled");
    }

    #[test]
    fn missing_props_are_neutral() {
        assert_eq!(LayerUniforms::from_props(&Value::Null, 0.0), LayerUniforms::identity());
    }

    #[test]
    fn transform_values_reach_the_uniforms() {
        let props = json!({"transform": {
            "scale": {"w": 50.0, "h": 200.0}, "rotation": 90.0, "opacity": 25.0,
            "position": {"x": 192.0, "y": -108.0}, "crop": {"left": 192.0, "bottom": 108.0}
        }});
        let u = LayerUniforms::from_props(&props, 0.0);
        assert_eq!(u.geo0[0], 0.5);
        assert_eq!(u.geo0[1], 2.0);
        assert!((u.geo0[2] - std::f32::consts::FRAC_PI_2).abs() < 1e-5);
        assert_eq!(u.opacity(), 0.25);
        assert!((u.geo1[0] - 0.1).abs() < 1e-6);
        assert!((u.geo1[1] + 0.1).abs() < 1e-6);
        assert!((u.crop[0] - 0.1).abs() < 1e-6);
        assert!((u.crop[3] - 0.1).abs() < 1e-6);
    }

    #[test]
    fn cropped_title_layout_composes_with_clip_transform() {
        let props = json!({
            "transform": {
                "position": {"x": 10.0, "y": -20.0},
                "scale": {"w": 200.0, "h": 150.0},
                "rotation": 0.0,
                "opacity": 100.0
            },
            "text": {
                "isTitle": true,
                "layout": {
                    "position": {"x": 400.0, "y": 120.0},
                    "scale": {"w": 76.0, "h": 60.0}
                }
            }
        });
        let uniforms = LayerUniforms::from_props(&props, 0.0);

        // The cropped text frame supplies its own placement/size while the
        // clip Transform tab remains additive/multiplicative on top of it.
        assert!((uniforms.geo0[0] - 1.52).abs() < 1e-5);
        assert!((uniforms.geo0[1] - 0.90).abs() < 1e-5);
        assert!((uniforms.geo1[0] - (410.0 / 1920.0)).abs() < 1e-6);
        assert!((uniforms.geo1[1] - (100.0 / 1080.0)).abs() < 1e-6);
    }

    #[test]
    fn expanded_filter_looks_reach_the_live_preview_uniforms() {
        let cases = [
            ("teal_orange", [0.0_f32, 1.05, 1.12, 0.0]),
            ("sepia", [0.0_f32, 1.0, 0.38, 0.0]),
            ("bleach", [0.0_f32, 1.30, 0.45, 0.0]),
            ("pastel", [0.045_f32, 0.88, 0.90, 0.0]),
        ];
        for (preset, expected) in cases {
            let props = json!({"effects": {"preset": {"id": preset, "intensity": 100.0}}});
            let uniforms = LayerUniforms::from_props(&props, 0.0);
            for channel in 0..4 {
                assert!((uniforms.light[channel] - expected[channel]).abs() < 1e-5,
                        "unexpected {preset} preview channel {channel}: {:?}", uniforms.light);
            }
        }
        let teal_orange = LayerUniforms::from_props(
            &json!({"effects": {"preset": {"id": "teal_orange", "intensity": 100.0}}}), 0.0);
        assert!((teal_orange.bal_s[2] - 0.15).abs() < 1e-5);
        assert!((teal_orange.bal_h[0] - 0.14).abs() < 1e-5);
    }

    #[test]
    fn keyframes_interpolate_transform_uniforms_on_the_native_preview_path() {
        let props = json!({"transform": {"position": {"x": 0.0, "y": 0.0},
            "scale": {"w": 100.0, "h": 100.0}, "rotation": 0.0, "opacity": 100.0}});
        let keyframes = json!([
            {"time": 1.0, "values": {"x": 0.0, "y": 100.0, "scaleW": 100.0, "scaleH": 100.0, "rotation": 0.0, "opacity": 100.0}},
            {"time": 3.0, "values": {"x": 960.0, "y": -100.0, "scaleW": 200.0, "scaleH": 50.0, "rotation": 90.0, "opacity": 40.0}}
        ]);
        let u = LayerUniforms::from_props_with_keyframes(&props, 2.0, &keyframes);
        assert!((u.geo1[0] - 0.25).abs() < 1e-5, "position X halfway");
        assert!((u.geo1[1] - 0.0).abs() < 1e-5, "position Y halfway");
        assert!((u.geo0[0] - 1.5).abs() < 1e-5, "scale X halfway");
        assert!((u.geo0[1] - 0.75).abs() < 1e-5, "scale Y halfway");
        assert!((u.geo0[2] - std::f32::consts::FRAC_PI_4).abs() < 1e-5, "rotation halfway");
        assert!((u.opacity() - 0.70).abs() < 1e-5, "opacity halfway");
        let before = LayerUniforms::from_props_with_keyframes(&props, 0.0, &keyframes);
        let after = LayerUniforms::from_props_with_keyframes(&props, 4.0, &keyframes);
        assert_eq!(before.geo0[0], 1.0);
        assert!((after.geo0[0] - 2.0).abs() < 1e-5);
    }

    #[test]
    fn crop_uniforms_clamp_negative_and_overwide_edges() {
        let props = json!({"transform": {"crop": {"left": -800.0, "right": 5000.0, "top": -30.0, "bottom": 5000.0}}});
        let uniforms = LayerUniforms::from_props(&props, 0.0);
        assert_eq!(uniforms.crop, [0.0, 0.45, 0.0, 0.45]);
    }

    #[test]
    fn keyframed_incoming_transition_is_mapped_to_native_uniforms() {
        let props = json!({"transform": {"opacity": 80.0}});
        let keyframes = json!([{"time": 0.0, "values": {"opacity": 60.0}}]);
        let u = LayerUniforms::from_props_with_keyframes_and_transition(
            &props, 0.0, &keyframes, Some(("wipeleft", 0.35))
        );
        assert!((u.opacity() - 0.60).abs() < 1e-5);
        // `wipeleft` reveals from left to right (positive X); `wiperight`
        // uses the opposite axis and is covered by the transition mapping test below.
        assert_eq!(u.transition, [1.0, 0.0, 0.35, 2.0]);
    }

    #[test]
    fn timeline_blend_modes_map_to_the_preview_compositor_indices() {
        let modes = [
            ("normal", 0.0), ("multiply", 1.0), ("darken", 2.0),
            ("lighten", 3.0), ("screen", 4.0), ("overlay", 5.0),
            ("softLight", 6.0), ("hardLight", 7.0), ("difference", 8.0),
            ("exclusion", 9.0), ("add", 10.0), ("subtract", 11.0),
            ("colorDodge", 12.0), ("colorBurn", 13.0),
            ("linearDodge", 14.0), ("linearBurn", 15.0),
        ];
        for (name, expected) in modes {
            let props = json!({"blendMode": name});
            let uniforms = LayerUniforms::from_props(&props, 0.0);
            assert_eq!(uniforms.fx2[1], expected, "incorrect blend-mode index for {name}");
        }
    }

    #[test]
    fn legacy_fractional_keyframe_opacity_is_read_as_a_fraction() {
        let frames = json!([{"time": 0.0, "values": {"opacity": 0.25}}]);
        let u = LayerUniforms::from_props_with_keyframes(&Value::Null, 0.0, &frames);
        assert!((u.opacity() - 0.25).abs() < 1e-5);
    }

    #[test]
    fn colour_and_effect_values_reach_the_uniforms() {
        let props = json!({
            "colors": {"light": {"exposure": 1.0, "contrast": 50.0}, "color": {"saturation": -100.0, "vibrance": 40.0},
                       "grading": {"shadows": {"hue": 0.0, "amount": 100.0}},
                       "hsl": {"selected": 3, "3": {"hue": 20.0, "saturation": 50.0, "lightness": 20.0}}},
            "effects": {"blur": {"enabled": true, "amount": 100.0, "mode": "gaussian"},
                        "grain": {"enabled": true, "amount": 80.0, "size": 30.0, "roughness": 50.0},
                        "pixelate": {"enabled": true, "size": 20.0, "blend": 100.0},
                        "mirror": {"enabled": true}}
        });
        let u = LayerUniforms::from_props(&props, 0.0);
        assert_eq!(u.light[0], 0.0);
        assert!((u.light[1] - 2.0_f32.sqrt()).abs() < 1e-5);
        assert_eq!(u.light[2], 0.0);
        assert!((u.light[3] - 0.4).abs() < 1e-6);
        assert!((u.tone0[0] - 0.04).abs() < 1e-6, "+1 exposure must be a gentle 0.04-stop lift");
        assert!((u.fx10[0] - 0.128).abs() < 1e-5);
        assert!((u.fx10[1] - 30.0).abs() < 1e-5);
        assert!((u.fx10[2] - 0.5).abs() < 1e-5);
        assert!(u.bal_s[0] > 0.2);
        assert_eq!(u.hsl[3][0], 20.0);
        assert_eq!(u.hsl[3][1], 0.5);
        assert_eq!(u.hsl[3][2], 0.1);
        assert_eq!(u.fx0[3], 1.0);
        assert!((u.fx0[2] - 8.0).abs() < 1e-5);
        assert_eq!(u.fx4[0], 20.0);
        assert_eq!(u.geo1[2], 1.0);
    }

    #[test]
    fn every_hsl_band_reaches_preview_uniforms_independent_of_selected_swatch() {
        let mut hsl = serde_json::Map::new();
        hsl.insert("selected".into(), json!(1));
        for index in 0..9 {
            hsl.insert(index.to_string(), json!({
                "hue": (index as f64) * 7.0 - 21.0,
                "saturation": (index as f64) * 10.0,
                "lightness": (index as f64) * -5.0
            }));
        }
        let props = json!({"colors": {"hsl": Value::Object(hsl)}});
        let uniforms = LayerUniforms::from_props(&props, 0.0);
        for index in 0..9 {
            assert!((uniforms.hsl[index][0] - (index as f32 * 7.0 - 21.0)).abs() < 1e-5);
            assert!((uniforms.hsl[index][1] - (index as f32 * 0.1)).abs() < 1e-5);
            assert!((uniforms.hsl[index][2] - (index as f32 * -0.025)).abs() < 1e-5);
        }
    }

    #[test]
    fn retained_effects_reach_the_preview_uniforms() {
        let props = json!({"effects": {
            "chromatic": {"enabled": true, "amount": 50.0, "angle": 90.0, "offset": 4.0},
            "pixelate": {"enabled": true, "size": 20.0, "blend": 50.0},
            "sharpen": {"enabled": true, "amount": 45.0, "radius": 5.0, "threshold": 10.0},
            "vignette": {"enabled": true, "amount": 50.0, "midpoint": 50.0, "roundness": 0.0, "feather": 65.0},
            "posterize": {"enabled": true, "levels": 6.0, "blend": 75.0},
            "scanlines": {"enabled": true, "spacing": 4.0, "amount": 32.0},
            "halftone": {"enabled": true, "size": 5.0, "angle": 45.0, "contrast": 48.0, "roundness": 75.0},
            "crt": {"enabled": true, "amount": 72.0, "spacing": 4.0, "curvature": 30.0, "hue": 265.0},
            "halation": {"enabled": true, "amount": 55.0, "radius": 18.0, "threshold": 68.0, "warmth": 80.0},
            "filmBurn": {"enabled": true, "amount": 42.0, "warmth": 70.0, "edge": 38.0, "flicker": 12.0},
            "lightLeak": {"enabled": true, "amount": 40.0, "warmth": 70.0, "position": 35.0},
            "mirror": {"enabled": true},
            "shake": {"enabled": true, "amount": 18.0, "frequency": 8.0, "smoothness": 35.0}
        }, "mask": {"enabled": true, "points": [[0.1,0.1],[0.9,0.1],[0.5,0.9]]}});
        let u = LayerUniforms::from_props(&props, 0.25);
        assert!((u.fx2[3] - 7.0).abs() < 1e-5);
        assert!((u.fx3[0] - std::f32::consts::FRAC_PI_2).abs() < 1e-5);
        assert!((u.fx4[0] - 10.0).abs() < 1e-5);
        assert!((u.fx4[1] - 6.0).abs() < 1e-5);
        assert!((u.fx5[2] - 4.0).abs() < 1e-5);
        assert!((u.fx6[2] - 10.0).abs() < 1e-5);
        assert!((u.fx6[0] - 0.75).abs() < 1e-5);
        assert!((u.fx11[0] - 0.72).abs() < 1e-5);
        assert!((u.fx11[3] - 265.0).abs() < 1e-5);
        assert!(u.fx12[0] > 0.0 && u.fx12[1] == 18.0);
        assert_eq!(u.mask0[0], 1.0);
        assert_eq!(u.mask0[1], 3.0);
        assert_eq!(u.mask_points[2][0], 0.5);
        assert!(u.fx7[1] > 0.0);
        assert!(u.fx8[1] > 0.0);
        assert_eq!(u.geo1[2], 1.0);
        assert_ne!(u.geo1[0], 0.0);
        assert!(u.fx0[0] > 0.0);
        assert!(u.fx1[1] > 0.0);
    }

    #[test]
    fn retired_effects_do_not_change_preview_uniforms() {
        let neutral = LayerUniforms::from_props(&Value::Null, 0.5);
        let legacy = json!({"effects": {
            "lens": {"enabled": true, "amount": 100.0},
            "fisheye": {"enabled": true, "amount": 100.0},
            "glitch": {"enabled": true, "amount": 100.0},
            "glow": {"enabled": true, "amount": 100.0, "radius": 100.0}
        }});
        let actual = LayerUniforms::from_props(&legacy, 0.5);
        assert_eq!(actual.fx2[1], neutral.fx2[1]);
        assert_eq!(actual.fx3[1], neutral.fx3[1]);
        assert_eq!(actual.fx3[2], neutral.fx3[2]);
        assert_eq!(actual.fx5, neutral.fx5);
        assert_eq!(actual.fx6[0..2], neutral.fx6[0..2]);
    }


    #[test]
    fn light_controls_have_separate_exposure_contrast_and_tonal_range_values() {
        let props = json!({"colors": {"light": {
            "exposure": 1.0, "contrast": 50.0, "shadows": 40.0,
            "highlights": -30.0, "blacks": 20.0, "whites": -15.0
        }}});
        let u = LayerUniforms::from_props(&props, 0.0);
        assert!((u.tone0[0] - 0.04).abs() < 1e-6);
        assert!((u.light[1] - 2.0_f32.sqrt()).abs() < 1e-5);
        assert!((u.tone0[2] - 0.4).abs() < 1e-6);
        assert!((u.tone0[3] + 0.3).abs() < 1e-6);
        assert!((u.tone1[0] - 0.2).abs() < 1e-6);
        assert!((u.tone1[1] + 0.15).abs() < 1e-6);
    }

    #[test]
    fn retro_preset_changes_the_same_uniform_path_as_other_presets() {
        let props = json!({"effects": {"preset": {"id": "retro", "intensity": 100.0}}});
        let u = LayerUniforms::from_props(&props, 0.0);
        assert!(u.light[1] < 1.0);
        assert!(u.light[2] < 1.0);
        assert!(u.tone0[1] > 0.0);
        assert!(u.bal_s[0] > 0.0);
    }

    #[test]
    fn new_transition_kinds_map_to_distinct_gpu_modes() {
        let props = serde_json::json!({});
        let expected = [
            ("zoom", 6.0), ("spin", 7.0), ("blur", 8.0), ("checker", 9.0),
            ("push", 11.0), ("flash", 13.0),
        ];
        for (name, mode) in expected {
            let uniforms = LayerUniforms::from_props_with_transition(&props, 0.0, Some((name, 0.4)));
            assert_eq!(uniforms.transition[2], 0.4);
            assert_eq!(uniforms.transition[3], mode, "unexpected transition mode for {name}");
        }
    }

    #[test]
    fn generic_wipe_and_slide_angles_reach_the_gpu_transition_axis() {
        let props = serde_json::json!({});
        let wipe = LayerUniforms::from_props_with_transition(&props, 0.0, Some(("wipe@45.000", 0.5)));
        let slide = LayerUniforms::from_props_with_transition(&props, 0.0, Some(("slide@-90.000", 0.25)));
        assert!((wipe.transition[0] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);
        assert!((wipe.transition[1] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);
        assert!((slide.transition[0]).abs() < 1e-5);
        assert!((slide.transition[1] + 1.0).abs() < 1e-5);
        assert_eq!(wipe.transition[3], 2.0);
        assert_eq!(slide.transition[3], 4.0);
    }

    #[test]
    fn dip_to_black_has_separate_incoming_and_outgoing_shader_modes() {
        let props = serde_json::json!({});
        let incoming = LayerUniforms::from_props_with_transition(&props, 0.0, Some(("dip", 0.6)));
        let outgoing = LayerUniforms::from_props_with_transitions(&props, 0.0, None, Some(("dip", 0.4)));
        let pushed_outgoing = LayerUniforms::from_props_with_transitions(&props, 0.0, None, Some(("push", 0.4)));
        assert_eq!(incoming.transition[3], 5.0);
        assert_eq!(outgoing.transition[3], 10.0);
        assert_eq!(pushed_outgoing.transition[2], 0.4);
        assert_eq!(pushed_outgoing.transition[3], 12.0);
    }

    #[test]
    fn transition_and_corner_distort_values_reach_the_uniforms() {
        let props = json!({"transform": {"distort": {"tl": 10.0, "tr": 20.0, "br": 30.0, "bl": 40.0}}});
        let u = LayerUniforms::from_props_with_transition(&props, 0.0, Some(("wiperight", 0.5)));
        assert_eq!(u.distort, [10.0, 20.0, 30.0, 40.0]);
        assert_eq!(u.transition, [-1.0, 0.0, 0.5, 2.0]);
    }

    #[test]
    fn corner_distortion_is_clamped_to_half_frame() {
        let props = json!({"transform": {"distort": {
            "tl": -2000.0, "tr": 900.0, "br": 1200.0, "bl": -800.0
        }}});
        let uniforms = LayerUniforms::from_props(&props, 0.0);
        assert_eq!(uniforms.distort, [-540.0, 540.0, 540.0, -540.0]);
    }

    #[test]
    fn sine_waves_reach_the_preview_uniforms() {
        let props = json!({"effects": {"sineWaves": {"enabled": true, "amount": 24.0, "frequency": 6.0, "speed": 2.5}}});
        let uniforms = LayerUniforms::from_props(&props, 1.0);
        assert_eq!(uniforms.fx9, [24.0, 6.0, 2.5, 0.0]);
    }

    #[test]
    fn disabled_sine_waves_keep_neutral_uniforms() {
        let props = json!({"effects": {"sineWaves": {"enabled": false, "amount": 24.0, "frequency": 6.0, "speed": 2.5}}});
        let uniforms = LayerUniforms::from_props(&props, 1.0);
        assert_eq!(uniforms.fx9, [0.0; 4]);
    }

    #[test]
    fn shake_moves_the_layer_over_time() {
        let props = json!({"effects": {"shake": {"enabled": true, "amount": 100.0, "frequency": 1.0, "smoothness": 0.0}}});
        let a = LayerUniforms::from_props(&props, 0.0);
        let b = LayerUniforms::from_props(&props, 0.25);
        assert_ne!(a.geo1[0], b.geo1[0]);
    }
}
