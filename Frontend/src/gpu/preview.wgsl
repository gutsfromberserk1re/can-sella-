// Stella preview layer shader: transform + colour grading + effects in ONE pass.
//
// Every parameter arrives in `Params` (built by params.rs from clip.props;
// the same uniforms and shader are used by preview and final export). All "px" values are in 1080p
// REFERENCE pixels, so a preview at any resolution matches the 1080p export.
// All sampling uses textureSampleLevel so loops/branches never break uniformity.

struct GradeParams {
    light: vec4<f32>,
    bal_s: vec4<f32>,
    bal_m: vec4<f32>,
    bal_h: vec4<f32>,
    hsl: array<vec4<f32>, 9>,
    fx0: vec4<f32>,
    fx1: vec4<f32>,
    fx2: vec4<f32>,
    fx3: vec4<f32>,
    fx4: vec4<f32>,
    fx5: vec4<f32>,
    fx6: vec4<f32>,
    fx7: vec4<f32>,
    fx8: vec4<f32>,
    fx9: vec4<f32>,
    tone0: vec4<f32>,
    tone1: vec4<f32>,
    fx10: vec4<f32>,
    fx11: vec4<f32>,
    fx12: vec4<f32>,
};

struct Params {
    size:  vec4<f32>, // src_w, src_h, target_w, target_h
    geo0:  vec4<f32>, // scale_x, scale_y, rotation_rad, opacity
    geo1:  vec4<f32>, // pos_x, pos_y (fractions of target), mirror(0/1), time_sec
    crop:  vec4<f32>, // left, right, top, bottom (fractions of source)
    transition: vec4<f32>, // axis_x, axis_y, progress, kind
    distort: vec4<f32>, // top-left, top-right, bottom-right, bottom-left
    light: vec4<f32>, // brightness(+), contrast(x), saturation(x), vibrance
    bal_s: vec4<f32>, // colour balance shadows    rgb
    bal_m: vec4<f32>, // colour balance midtones   rgb
    bal_h: vec4<f32>, // colour balance highlights rgb
    hsl:   array<vec4<f32>, 9>, // all + eight independent hue bands: hue_deg, sat(-1..1), lightness, reserved
    fx0:   vec4<f32>, // sharpen_amount, sharpen_radius_px, blur_value, blur_mode(0 off,1 gauss,2 motion,3 zoom)
    fx1:   vec4<f32>, // blur_angle_rad, vignette_amount(-1..1), vignette_mid, vignette_feather
    fx2:   vec4<f32>, // vignette_aspect, blend_mode_index, reserved, chroma_px
    fx3:   vec4<f32>, // chroma_angle_rad, colour_balance_active, reserved, reserved
    fx4:   vec4<f32>, // pixelate_px(0=off), posterize_levels(0=off), posterize_blend, unused
    fx5:   vec4<f32>, // hsl_active, basic_grade_active, scan_spacing_px(0=off), scan_amount
    fx6:   vec4<f32>, // reserved, reserved, halftone_size_px(0=off), halftone_contrast
    fx7:   vec4<f32>, // halftone_angle_rad, burn_amount, burn_warmth, burn_spread
    fx8:   vec4<f32>, // burn_flicker, leak_amount, leak_warmth, leak_position
    fx9:   vec4<f32>, // sine_wave_amplitude_px, frequency_cycles, speed_hz, reserved
    tone0: vec4<f32>, // exposure_ev, brightness_add, shadows, highlights
    tone1: vec4<f32>, // blacks, whites, reserved, reserved
    fx10:  vec4<f32>, // grain_amount, grain_size_px, roughness, reserved
    fx11:  vec4<f32>, // CRT amount, scan spacing px, curvature, tint hue degrees
    fx12:  vec4<f32>, // halation amount, radius px, highlight threshold, warmth
    levels: vec4<f32>, // black, white, gamma, active
    curves: array<vec4<f32>, 36>, // rgb, red, green, blue curves, 33 samples each (nine vec4 per channel)
    mask0: vec4<f32>, // clip mask: enabled, point count
    mask_points: array<vec4<f32>, 256>, // clip-local polygon points (xy)
    adjustment_mask0: vec4<f32>, // effect-only mask: enabled, point count
    adjustment_mask_points: array<vec4<f32>, 256>, // composition-normalized polygon
    base_grade: GradeParams, // clip grade before adjustment-layer properties are merged
};

@group(0) @binding(0) var source_texture: texture_2d<f32>;
@group(0) @binding(1) var source_sampler: sampler;
@group(0) @binding(2) var<uniform> u: Params;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

/* Inverse projective mapping for a four-corner pin. The former bilinear
   displacement made diagonal detail bend. A homography keeps straight source
   lines straight while allowing each corner to move independently. */
fn inverse_corner_pin(uv: vec2<f32>, distort_px: vec4<f32>) -> vec2<f32> {
    let p0 = vec2<f32>(0.0, distort_px.x / 1080.0);
    let p1 = vec2<f32>(1.0, distort_px.y / 1080.0);
    let p2 = vec2<f32>(1.0, 1.0 + distort_px.z / 1080.0);
    let p3 = vec2<f32>(0.0, 1.0 + distort_px.w / 1080.0);

    let dx1 = p1.x - p2.x;
    let dx2 = p3.x - p2.x;
    let dx3 = p0.x - p1.x + p2.x - p3.x;
    let dy1 = p1.y - p2.y;
    let dy2 = p3.y - p2.y;
    let dy3 = p0.y - p1.y + p2.y - p3.y;
    let projective_denom = dx1 * dy2 - dx2 * dy1;

    var g: f32 = 0.0;
    var h: f32 = 0.0;
    if (abs(projective_denom) > 0.000001) {
        g = (dx3 * dy2 - dx2 * dy3) / projective_denom;
        h = (dx1 * dy3 - dx3 * dy1) / projective_denom;
    }

    let a = p1.x - p0.x + g * p1.x;
    let b = p3.x - p0.x + h * p3.x;
    let c = p0.x;
    let d = p1.y - p0.y + g * p1.y;
    let e = p3.y - p0.y + h * p3.y;
    let f = p0.y;

    let aa = a - uv.x * g;
    let bb = b - uv.x * h;
    let cc = uv.x - c;
    let dd = d - uv.y * g;
    let ee = e - uv.y * h;
    let ff = uv.y - f;
    let determinant = aa * ee - bb * dd;
    if (abs(determinant) < 0.000001) {
        return vec2<f32>(-1.0, -1.0);
    }

    let source_u = (cc * ee - bb * ff) / determinant;
    let source_v = (aa * ff - cc * dd) / determinant;
    return vec2<f32>(source_u, source_v);
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0)
    );
    var out: VertexOut;
    let p = positions[index];
    out.position = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
    return out;
}

const PI: f32 = 3.14159265;
const GOLDEN: f32 = 2.39996323;

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn sat3(c: vec3<f32>) -> vec3<f32> {
    return clamp(c, vec3<f32>(0.0, 0.0, 0.0), vec3<f32>(1.0, 1.0, 1.0));
}

fn fetch_sample(uv: vec2<f32>) -> vec4<f32> {
    let c = clamp(uv, vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0));
    return textureSampleLevel(source_texture, source_sampler, c, 0.0);
}

fn fetch(uv: vec2<f32>) -> vec3<f32> {
    return fetch_sample(uv).rgb;
}

// Gaussian-weighted Vogel-disk blur. `ruv` = source-uv per reference pixel.
fn blur_gauss(uv: vec2<f32>, sigma: f32, ruv: vec2<f32>) -> vec3<f32> {
    var acc = fetch(uv);
    var wsum = 1.0;
    let reach = sigma * 2.5;
    for (var i = 0; i < 20; i = i + 1) {
        let fi = f32(i);
        let r = sqrt((fi + 0.5) / 20.0) * reach;
        let a = fi * GOLDEN;
        let w = exp(-0.5 * (r * r) / (sigma * sigma));
        acc = acc + fetch(uv + vec2<f32>(cos(a), sin(a)) * r * ruv) * w;
        wsum = wsum + w;
    }
    return acc / wsum;
}

fn blur_motion(uv: vec2<f32>, len_px: f32, angle: f32, ruv: vec2<f32>) -> vec3<f32> {
    let dir = vec2<f32>(cos(angle), sin(angle)) * ruv;
    var acc = vec3<f32>(0.0, 0.0, 0.0);
    for (var i = 0; i < 16; i = i + 1) {
        let t = (f32(i) / 15.0 - 0.5) * len_px;
        acc = acc + fetch(uv + dir * t);
    }
    return acc / 16.0;
}

fn blur_zoom(uv: vec2<f32>, strength: f32) -> vec3<f32> {
    let c = vec2<f32>(0.5, 0.5);
    var acc = vec3<f32>(0.0, 0.0, 0.0);
    for (var i = 0; i < 16; i = i + 1) {
        let t = f32(i) / 15.0;
        acc = acc + fetch(c + (uv - c) * (1.0 - strength * t));
    }
    return acc / 16.0;
}

fn hue_rotate(c: vec3<f32>, deg: f32) -> vec3<f32> {
    let a = radians(deg);
    let cs = cos(a);
    let sn = sin(a);
    let r = dot(c, vec3<f32>(0.213 + cs * 0.787 - sn * 0.213, 0.715 - cs * 0.715 - sn * 0.715, 0.072 - cs * 0.072 + sn * 0.928));
    let g = dot(c, vec3<f32>(0.213 - cs * 0.213 + sn * 0.143, 0.715 + cs * 0.285 + sn * 0.140, 0.072 - cs * 0.072 - sn * 0.283));
    let b = dot(c, vec3<f32>(0.213 - cs * 0.213 - sn * 0.787, 0.715 - cs * 0.715 + sn * 0.715, 0.072 + cs * 0.928 + sn * 0.072));
    return vec3<f32>(r, g, b);
}

fn hue_rgb(degrees_value: f32) -> vec3<f32> {
    let h = fract(degrees_value / 360.0) * 6.0;
    let r = clamp(abs(h - 3.0) - 1.0, 0.0, 1.0);
    let g = clamp(2.0 - abs(h - 2.0), 0.0, 1.0);
    let b = clamp(2.0 - abs(h - 4.0), 0.0, 1.0);
    return vec3<f32>(r, g, b);
}

// Blur only the part of the image above the halation threshold. This creates
// a soft optical highlight bloom instead of simply blurring the whole frame.
fn blur_highlights(uv: vec2<f32>, radius_px: f32, threshold: f32, ruv: vec2<f32>) -> vec3<f32> {
    var acc = max(fetch(uv) - vec3<f32>(threshold), vec3<f32>(0.0));
    var weight_sum = 1.0;
    for (var i = 0; i < 20; i = i + 1) {
        let fi = f32(i);
        let r = sqrt((fi + 0.5) / 20.0) * radius_px * 2.2;
        let a = fi * GOLDEN;
        let w = exp(-0.5 * (r * r) / max(radius_px * radius_px, 0.25));
        let sample_value = max(fetch(uv + vec2<f32>(cos(a), sin(a)) * r * ruv)
            - vec3<f32>(threshold), vec3<f32>(0.0));
        acc = acc + sample_value * w;
        weight_sum = weight_sum + w;
    }
    return acc / weight_sum;
}

fn mask_contains(point: vec2<f32>, count: i32) -> bool {
    var inside = false;
    let safe_count = clamp(count, 0, 256);
    var j = max(safe_count - 1, 0);
    // Iterate only the vertices this polygon actually uses. This avoids paying
    // the full 256-vertex cost for the common small-mask case.
    for (var i = 0; i < safe_count; i = i + 1) {
        let pi = u.mask_points[i].xy;
        let pj = u.mask_points[j].xy;
        let crosses = ((pi.y > point.y) != (pj.y > point.y))
            && (point.x < (pj.x - pi.x) * (point.y - pi.y) / (pj.y - pi.y + 0.000001) + pi.x);
        if (crosses) { inside = !inside; }
        j = i;
    }
    return inside;
}

fn adjustment_mask_contains(point: vec2<f32>, count: i32) -> bool {
    var inside = false;
    let safe_count = clamp(count, 0, 256);
    var j = max(safe_count - 1, 0);
    for (var i = 0; i < safe_count; i = i + 1) {
        let pi = u.adjustment_mask_points[i].xy;
        let pj = u.adjustment_mask_points[j].xy;
        let crosses = ((pi.y > point.y) != (pj.y > point.y))
            && (point.x < (pj.x - pi.x) * (point.y - pi.y) / (pj.y - pi.y + 0.000001) + pi.x);
        if (crosses) { inside = !inside; }
        j = i;
    }
    return inside;
}

fn current_grade_params() -> GradeParams {
    return GradeParams(
        u.light, u.bal_s, u.bal_m, u.bal_h, u.hsl,
        u.fx0, u.fx1, u.fx2, u.fx3, u.fx4, u.fx5, u.fx6, u.fx7, u.fx8, u.fx9,
        u.tone0, u.tone1, u.fx10, u.fx11, u.fx12
    );
}

// Centre hue (degrees) for HSL bands 1..8: red, orange, yellow, green,
// cyan, blue, violet, magenta. Band 0 is the global/all-colours adjustment.
fn range_center(i: f32) -> f32 {
    if (i < 1.5) { return 0.0; }
    if (i < 2.5) { return 30.0; }
    if (i < 3.5) { return 60.0; }
    if (i < 4.5) { return 120.0; }
    if (i < 5.5) { return 180.0; }
    if (i < 6.5) { return 240.0; }
    if (i < 7.5) { return 270.0; }
    return 330.0;
}

fn hsl_range_weight(source: vec3<f32>, center: f32) -> f32 {
    let mx = max(source.r, max(source.g, source.b));
    let mn = min(source.r, min(source.g, source.b));
    var hue = degrees(atan2(1.7320508 * (source.g - source.b), 2.0 * source.r - source.g - source.b));
    if (hue < 0.0) { hue = hue + 360.0; }
    var distance = abs(hue - center);
    distance = min(distance, 360.0 - distance);
    return (1.0 - smoothstep(15.0, 45.0, distance)) * smoothstep(0.02, 0.15, mx - mn);
}

// Value of one channel's curve (0 = rgb, 1 = red, 2 = green, 3 = blue) at x.
fn curve_at(ch: u32, x: f32) -> f32 {
    let t = clamp(x, 0.0, 1.0) * 32.0;
    let i = min(u32(t), 31u);
    let f = t - f32(i);
    let base = ch * 9u;
    let j = i + 1u;
    let a = u.curves[base + (i >> 2u)][i & 3u];
    let b = u.curves[base + (j >> 2u)][j & 3u];
    return mix(a, b, f);
}

// Master curve first, then the individual red / green / blue curves.
fn curve_apply(c: vec3<f32>) -> vec3<f32> {
    let r = curve_at(0u, c.r);
    let g = curve_at(0u, c.g);
    let b = curve_at(0u, c.b);
    return vec3<f32>(curve_at(1u, r), curve_at(2u, g), curve_at(3u, b));
}

// Row index (in 1080p reference rows) of tap `i` of 6 spread over one output pixel. Averaging the
// taps keeps rows that are thinner than a pixel from aliasing when the preview runs below 1080p.
fn row_tap(lin_y: f32, ref_h: f32, foot: f32, i: i32) -> f32 {
    return floor(lin_y * ref_h + ((f32(i) + 0.5) / 6.0 - 0.5) * foot);
}

fn apply_grade_effects(
    initial_col: vec3<f32>,
    lin: vec2<f32>,
    l: vec2<f32>,
    suv: vec2<f32>,
    ruv: vec2<f32>,
    ref_px: vec2<f32>,
    screen_uv: vec2<f32>,
    target_size: vec2<f32>,
    time_sec: f32,
    transition_kind: i32,
    transition_progress: f32,
    p: GradeParams
) -> vec3<f32> {
    var col = initial_col;
    let blur_mode = i32(p.fx0.w + 0.5);
    var sigma = 0.0;
    if (blur_mode == 1) { sigma = p.fx0.z; }
    if (transition_kind == 8) {
        let transition_blur = (1.0 - transition_progress) * 8.0;
        if (transition_blur > 0.25) {
            col = blur_gauss(suv, transition_blur, ruv);
        }
    } else if (sigma > 0.25) {
        col = blur_gauss(suv, sigma, ruv);
    } else if (blur_mode == 2) {
        col = blur_motion(suv, p.fx0.z, p.fx1.x, ruv);
    } else if (blur_mode == 3) {
        col = blur_zoom(suv, p.fx0.z);
    }

    // chromatic aberration + glitch (RGB split)
    var shift = vec2<f32>(0.0, 0.0);
    if (abs(p.fx2.w) > 0.01) {
        shift = vec2<f32>(cos(p.fx3.x), sin(p.fx3.x)) * p.fx2.w;
    }
    if (abs(shift.x) + abs(shift.y) > 0.01) {
        let off = shift * ruv;
        col.r = fetch(suv + off).r;
        col.b = fetch(suv - off).b;
    }

    // sharpen (unsharp mask)
    if (p.fx0.x > 0.001) {
        let rad = max(p.fx0.y, 1.0);
        var bl = fetch(suv + vec2<f32>(rad, 0.0) * ruv);
        bl = bl + fetch(suv - vec2<f32>(rad, 0.0) * ruv);
        bl = bl + fetch(suv + vec2<f32>(0.0, rad) * ruv);
        bl = bl + fetch(suv - vec2<f32>(0.0, rad) * ruv);
        bl = bl * 0.25;
        col = col + (col - bl) * p.fx0.x;
    }

    // ---------------------------------------------------------- colour grading
    // All of these are per-pixel stages. A neutral clip is common, so the CPU
    // sets uniform feature flags and the GPU skips complete sections instead
    // of calculating eight HSL hue masks and several luma curves that multiply
    // by zero. Each flag is uniform across the draw, so this branch is coherent.
    if (p.fx5.y > 0.5) {
        // Exposure is a real stop-based multiplier; brightness remains a gentle
        // additive trim. Apply contrast around middle grey before saturation.
        col = col * exp2(clamp(p.tone0.x, -4.0, 4.0));
        col = (col - vec3<f32>(0.5, 0.5, 0.5)) * p.light.y
            + vec3<f32>(0.5 + p.tone0.y, 0.5 + p.tone0.y, 0.5 + p.tone0.y);
        let lm = luma(col);
        col = sat3(vec3<f32>(lm, lm, lm) + (col - vec3<f32>(lm, lm, lm)) * p.light.z);
        // Separate tonal ranges. These smooth masks make blacks/whites distinct
        // from the broader shadows/highlights controls and prevent abrupt clipping.
        let tone_luma = luma(col);
        let shadow_mask = 1.0 - smoothstep(0.10, 0.62, tone_luma);
        let highlight_mask = smoothstep(0.38, 0.94, tone_luma);
        let black_mask = 1.0 - smoothstep(0.015, 0.30, tone_luma);
        let white_mask = smoothstep(0.70, 0.995, tone_luma);
        let tonal_adjust = p.tone0.z * shadow_mask * 0.18
            + p.tone0.w * highlight_mask * 0.18
            + p.tone1.x * black_mask * 0.16
            + p.tone1.y * white_mask * 0.16;
        col = sat3(col + vec3<f32>(tonal_adjust, tonal_adjust, tonal_adjust));

        // vibrance: boosts low-saturation pixels more
        if (abs(p.light.w) > 0.001) {
            let mx = max(col.r, max(col.g, col.b));
            let mn = min(col.r, min(col.g, col.b));
            let boost = 1.0 + p.light.w * (1.0 - (mx - mn));
            let lv = luma(col);
            col = sat3(vec3<f32>(lv, lv, lv) + (col - vec3<f32>(lv, lv, lv)) * boost);
        }
    } else {
        // The original neutral grading path still clamped after its saturation
        // pass. Keep that clamp when grading is skipped so sharpen/HSL inputs
        // retain the same 0..1 range without paying for the rest of the curves.
        col = sat3(col);
    }

    // HSL mixer: keep all eight colour bands active when needed, but skip every
    // atan2/smoothstep hue-mask calculation on untouched clips.
    if (p.fx5.x > 0.5) {
        let hsl_source = col;
        let w1 = hsl_range_weight(hsl_source, range_center(1.0));
        let w2 = hsl_range_weight(hsl_source, range_center(2.0));
        let w3 = hsl_range_weight(hsl_source, range_center(3.0));
        let w4 = hsl_range_weight(hsl_source, range_center(4.0));
        let w5 = hsl_range_weight(hsl_source, range_center(5.0));
        let w6 = hsl_range_weight(hsl_source, range_center(6.0));
        let w7 = hsl_range_weight(hsl_source, range_center(7.0));
        let w8 = hsl_range_weight(hsl_source, range_center(8.0));
        let total_weight = w1 + w2 + w3 + w4 + w5 + w6 + w7 + w8;
        let band_scale = min(total_weight, 1.0);
        let band_hue = (p.hsl[1].x * w1 + p.hsl[2].x * w2 + p.hsl[3].x * w3 + p.hsl[4].x * w4
            + p.hsl[5].x * w5 + p.hsl[6].x * w6 + p.hsl[7].x * w7 + p.hsl[8].x * w8)
            / max(total_weight, 0.0001) * band_scale;
        let band_saturation = (p.hsl[1].y * w1 + p.hsl[2].y * w2 + p.hsl[3].y * w3 + p.hsl[4].y * w4
            + p.hsl[5].y * w5 + p.hsl[6].y * w6 + p.hsl[7].y * w7 + p.hsl[8].y * w8)
            / max(total_weight, 0.0001) * band_scale;
        let band_lightness = (p.hsl[1].z * w1 + p.hsl[2].z * w2 + p.hsl[3].z * w3 + p.hsl[4].z * w4
            + p.hsl[5].z * w5 + p.hsl[6].z * w6 + p.hsl[7].z * w7 + p.hsl[8].z * w8)
            / max(total_weight, 0.0001) * band_scale;
        let hsl_hue = p.hsl[0].x + band_hue;
        let hsl_saturation = p.hsl[0].y + band_saturation;
        let hsl_lightness = p.hsl[0].z + band_lightness;
        if (abs(hsl_hue) > 0.001 || abs(hsl_saturation) > 0.001 || abs(hsl_lightness) > 0.001) {
            let hr = hue_rotate(col, hsl_hue);
            let lh = luma(hr);
            var res = vec3<f32>(lh, lh, lh) + (hr - vec3<f32>(lh, lh, lh)) * max(0.0, 1.0 + hsl_saturation);
            res = res + vec3<f32>(hsl_lightness, hsl_lightness, hsl_lightness);
            col = sat3(res);
        }
    }

    // Colour balance has its own flag so neutral wheels do not calculate
    // three more luma masks for every fragment.
    if (p.fx3.y > 0.5) {
        let lb = luma(col);
        let w_s = clamp((0.333 - lb) * 4.0 + 0.5, 0.0, 1.0) * 0.7;
        let w_m = clamp((lb - 0.333) * 4.0 + 0.5, 0.0, 1.0) * clamp((1.0 - lb - 0.333) * 4.0 + 0.5, 0.0, 1.0) * 0.7;
        let w_h = clamp((lb + 0.333 - 1.0) * 4.0 + 0.5, 0.0, 1.0) * 0.7;
        col = sat3(col + p.bal_s.xyz * w_s + p.bal_m.xyz * w_m + p.bal_h.xyz * w_h);
    }

    // Levels (black / white point, gamma) then curves: tone shaping after the colour work.
    if (u.levels.w > 0.5) {
        let range = max(u.levels.y - u.levels.x, 0.004);
        let scaled = clamp((col - vec3<f32>(u.levels.x, u.levels.x, u.levels.x)) / range, vec3<f32>(0.0, 0.0, 0.0), vec3<f32>(1.0, 1.0, 1.0));
        let inv = 1.0 / max(u.levels.z, 0.05);
        col = pow(scaled, vec3<f32>(inv, inv, inv));
    }
    if (u.fx3.z > 0.5) {
        col = curve_apply(col);
    }

    // ---------------------------------------------------------------- effects
    // vignette (negative = lightens the edges)
    if (abs(p.fx1.y) > 0.001) {
        let pv = (lin - vec2<f32>(0.5, 0.5)) * vec2<f32>(p.fx2.x, 1.0) * 2.0;
        let dv = length(pv) * 0.7071;
        let m = smoothstep(p.fx1.z * 0.9, p.fx1.z * 0.9 + max(p.fx1.w, 0.01) * 0.8, dv);
        if (p.fx1.y > 0.0) {
            col = col * (1.0 - p.fx1.y * m);
        } else {
            col = col + (vec3<f32>(1.0, 1.0, 1.0) - col) * (-p.fx1.y) * m;
        }
    }

    // posterize
    if (p.fx4.y > 1.5) {
        let steps = p.fx4.y - 1.0;
        let q = floor(col * steps + vec3<f32>(0.5, 0.5, 0.5)) / steps;
        col = mix(col, q, p.fx4.z);
    }

    // Halftone with a proper roundness control: 100% is a circular dot,
    // 0% is a square cell. Smooth edges keep the pattern live at proxy sizes.
    if (p.fx6.z > 0.5) {
        let xy = lin * ref_px;
        let sz = p.fx6.z;
        let ca = cos(p.fx7.x);
        let sa = sin(p.fx7.x);
        let a = xy.x * ca + xy.y * sa + sz * 0.5;
        let b = -xy.x * sa + xy.y * ca + sz * 0.5;
        let px = (a - sz * floor(a / sz)) - sz * 0.5;
        let py = (b - sz * floor(b / sz)) - sz * 0.5;
        let offset = vec2<f32>(px, py);
        let circular_distance = length(offset);
        let square_distance = max(abs(px), abs(py));
        let distance_value = mix(square_distance, circular_distance, clamp(p.fx6.x, 0.0, 1.0));
        let ink = pow(clamp(1.0 - luma(col), 0.0, 1.0), mix(1.35, 0.65, p.fx6.w));
        let radius = ink * sz * 0.5 * mix(0.92, 1.0, p.fx6.w);
        let edge = max(fwidth(distance_value) * 1.35, 0.45);
        let dot_coverage = 1.0 - smoothstep(radius - edge, radius + edge, distance_value);
        col = mix(col, vec3<f32>(0.015, 0.015, 0.02), dot_coverage);
    }

    // scanlines
    if (p.fx5.z > 0.5) {
        let foot = max(fwidth(lin.y) * ref_px.y, 0.001);
        var dark = 0.0;
        for (var i = 0; i < 6; i = i + 1) {
            let row = row_tap(lin.y, ref_px.y, foot, i);
            let rr = row - p.fx5.z * floor(row / p.fx5.z);
            dark = dark + select(0.0, 1.0, rr < 1.0);
        }
        col = col * (1.0 - p.fx5.w * dark / 6.0);
    }

    // CRT phosphor tint and row structure. The hue is user-selectable, and
    // the original luminance is retained so the effect remains readable.
    if (p.fx11.x > 0.001) {
        let crt_amount = clamp(p.fx11.x, 0.0, 1.0);
        let crt_hue = hue_rgb(p.fx11.w);
        let lum = luma(col);
        let phosphor = vec3<f32>(0.10, 0.11, 0.14) + crt_hue * (0.30 + lum * 0.70);
        let tinted = mix(col, col * 0.52 + phosphor * 0.70, crt_amount * 0.72);
        // Rows repeat every `Line Spacing` reference pixels (1080p units, like the Scanlines
        // effect): one bright row, the rest dimmed along a cosine.
        let period = max(p.fx11.y, 1.0);
        let foot = max(fwidth(lin.y) * ref_px.y, 0.001);
        var beam = 0.0;
        for (var i = 0; i < 6; i = i + 1) {
            beam = beam + 0.5 + 0.5 * cos(6.28318531 * row_tap(lin.y, ref_px.y, foot, i) / period);
        }
        beam = beam / 6.0;
        let scan = 0.72 + 0.28 * beam;
        col = sat3(tinted * mix(1.0, scan, crt_amount * 0.9));
    }

    // Halation: warm, thresholded highlight glow. This uses the same shader
    // and sampling path in live preview and the final export compositor.
    if (p.fx12.x > 0.001) {
        let glow = blur_highlights(suv, max(p.fx12.y, 1.0), p.fx12.z, ruv);
        let warmth = clamp(p.fx12.w, 0.0, 1.0);
        let warm_tint = mix(vec3<f32>(1.0, 0.83, 0.72), vec3<f32>(1.0, 0.97, 0.91), warmth);
        col = sat3(col + glow * warm_tint * p.fx12.x * 1.45);
    }

    // film burn (edge glow)
    if (p.fx7.y > 0.0001) {
        let spread = max(p.fx7.w, 0.01);
        let e = max(0.0, (abs(lin.x - 0.5) * 2.0 - (1.0 - spread)) / spread) * (1.0 + sin(time_sec * 8.0 * PI) * p.fx8.x);
        col = sat3(col + vec3<f32>(p.fx7.y * p.fx7.z, p.fx7.y * 0.28, p.fx7.y * 0.06) * e);
    }

    // light leak
    if (p.fx8.y > 0.0001) {
        let radius = clamp(0.14 + p.fx8.z * 0.38, 0.14, 0.52);
        let hot = max(0.0, 1.0 - abs(lin.x - p.fx8.w) / radius);
        col = sat3(col + vec3<f32>(p.fx8.y, p.fx8.y * (0.25 + p.fx8.z * 0.2), p.fx8.y * (1.0 - p.fx8.z) * 0.25) * hot);
    }

    // Film grain: Size is 1..8 reference pixels (1080p units, so it looks the same at any preview
    // size), Roughness the strength of the contrast of the noise. It changes 24 times a second.
    if (p.fx10.x > 0.0001) {
        let grain_size = max(1.0, (1.0 + (p.fx10.y - 1.0) / 99.0 * 7.0) * target_size.y / 1080.0);
        let frame = floor(time_sec * 24.0);
        let cell = floor(screen_uv * target_size / grain_size) + vec2<f32>(frame * 37.0, frame * 17.0);
        let seed = dot(cell, vec2<f32>(12.9898, 78.233));
        let random_value = fract(sin(seed) * 43758.5453) * 2.0 - 1.0;
        let rough = mix(0.55, 1.35, p.fx10.z);
        let grain = random_value * p.fx10.x * rough;
        col = sat3(col + vec3<f32>(grain, grain, grain));
    }

    return col;
}

fn evaluate_layer(in: VertexOut) -> vec4<f32> {
    let tgt = u.size.zw;
    let k = tgt.y / 1080.0; // target px per 1080p reference px

    // ---------------------------------------------------------------- geometry
    // Crop removes source-edge pixels; it must not shrink the source aspect
    // and then scale the remaining image back up (the old behaviour zoomed in).
    let src_aspect = u.size.x / u.size.y;
    let tgt_aspect = tgt.x / tgt.y;
    var fit = vec2<f32>(1.0, 1.0);
    if (src_aspect > tgt_aspect) {
        fit.y = tgt_aspect / src_aspect;
    } else {
        fit.x = src_aspect / tgt_aspect;
    }
    let base_px = fit * tgt;                               // fitted size, before user scale
    let layer_px = base_px * vec2<f32>(u.geo0.x, u.geo0.y); // after user scale

    // target pixel -> layer space: undo position, then rotation, then scale
    var p = (in.uv - vec2<f32>(0.5, 0.5)) * tgt - vec2<f32>(u.geo1.x, u.geo1.y) * tgt;
    let transition_progress = clamp(u.transition.z, 0.0, 1.0);
    let transition_kind = i32(u.transition.w + 0.5);
    // Zoom and spin are distinct spatial reveals rather than directional slides.
    if (transition_kind == 6) {
        p = p / mix(0.32, 1.0, transition_progress);
    } else if (transition_kind == 7) {
        let spin_scale = mix(0.48, 1.0, transition_progress);
        let spin_angle = (1.0 - transition_progress) * 1.35 * PI;
        let spin_cs = cos(spin_angle);
        let spin_sn = sin(spin_angle);
        p = vec2<f32>(spin_cs * p.x + spin_sn * p.y, -spin_sn * p.x + spin_cs * p.y) / spin_scale;
    }
    if (transition_kind == 4) {
        let slide_axis = normalize(u.transition.xy + vec2<f32>(0.0001, 0.0001));
        p = p + slide_axis * (1.0 - transition_progress) * max(tgt.x, tgt.y) * 1.25;
    } else if (transition_kind == 11) {
        // Incoming half of push: bring the new clip in from the right.
        let push_axis = normalize(u.transition.xy + vec2<f32>(0.0001, 0.0001));
        p = p - push_axis * (1.0 - transition_progress) * max(tgt.x, tgt.y) * 1.25;
    } else if (transition_kind == 12) {
        // Outgoing half of push: move the previous clip left as the new one enters.
        let push_axis = normalize(u.transition.xy + vec2<f32>(0.0001, 0.0001));
        p = p + push_axis * transition_progress * max(tgt.x, tgt.y) * 1.25;
    }
    // Most clips have no rotation. Avoid per-fragment trig for the identity case.
    if (abs(u.geo0.z) > 0.0001) {
        let cs = cos(u.geo0.z);
        let sn = sin(u.geo0.z);
        p = vec2<f32>(cs * p.x + sn * p.y, -sn * p.x + cs * p.y);
    }
    var l = p / layer_px + vec2<f32>(0.5, 0.5);

    // anti-aliased layer edge
    let edge_px = min(min(l.x, 1.0 - l.x) * layer_px.x, min(l.y, 1.0 - l.y) * layer_px.y);
    let coverage = clamp(edge_px + 0.5, 0.0, 1.0);
    if (coverage <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let lin = l; // layer coords before any warp (used for vignette / overlays)

    if (u.geo1.z > 0.5) { l.x = 1.0 - l.x; } // mirror

    // Identity distortion is by far the common case. Skip the per-pixel
    // homography solve unless at least one corner was actually moved.
    if (any(abs(u.distort) > vec4<f32>(0.001, 0.001, 0.001, 0.001))) {
        l = inverse_corner_pin(l, u.distort);
    }
    if (any(l < vec2<f32>(0.0, 0.0)) || any(l > vec2<f32>(1.0, 1.0))) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }

    // pixelate changes the sample coordinate, not the clip geometry. Keeping
    // it separate lets an adjustment-layer mask blend the pixelated sample
    // with the clip's original sample outside the polygon.
    let ref_px = base_px / k; // layer size in reference px

    // The crop is a transparent cut-out over the original, unchanged source
    // geometry. This keeps subject scale/position stable while crop values move.
    let crop_right = 1.0 - u.crop.y;
    let crop_bottom = 1.0 - u.crop.w;
    let crop_edge_px = min(min((l.x - u.crop.x) * u.size.x, (crop_right - l.x) * u.size.x),
                           min((l.y - u.crop.z) * u.size.y, (crop_bottom - l.y) * u.size.y));
    let crop_coverage = clamp(crop_edge_px + 0.5, 0.0, 1.0);
    if (crop_coverage <= 0.0) { return vec4<f32>(0.0, 0.0, 0.0, 0.0); }
    if (u.mask0.x > 0.5 && !mask_contains(l, i32(u.mask0.y + 0.5))) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let ruv = k / base_px; // source-uv per reference pixel

    // A masked adjustment layer needs two possible source paths: the adjusted
    // path inside the polygon and the original clip grade outside it. Branch
    // before sampling so each pixel runs only one grade/effect stack.
    var col = vec3<f32>(0.0, 0.0, 0.0);
    var output_source_alpha = 1.0;
    if (u.adjustment_mask0.x > 0.5) {
        let is_inside_adjustment = adjustment_mask_contains(
            in.uv, i32(u.adjustment_mask0.y + 0.5)
        );
        if (is_inside_adjustment) {
            var sample_l = l;
            if (u.fx4.x > 1.0) {
                sample_l = (floor(sample_l * ref_px / u.fx4.x) + vec2<f32>(0.5, 0.5)) * u.fx4.x / ref_px;
            }
            var suv = sample_l;
            if (u.fx9.x > 0.001) {
                let phase = suv.y * u.fx9.y * 2.0 * PI + u.geo1.w * u.fx9.z * 2.0 * PI;
                suv.x = suv.x + sin(phase) * u.fx9.x * ruv.x;
            }
            if (u.fx11.x > 0.001) {
                let centered = suv - vec2<f32>(0.5, 0.5);
                let radius2 = dot(centered, centered);
                let bend = u.fx11.z * u.fx11.x * 0.34;
                suv = vec2<f32>(0.5, 0.5) + centered * (1.0 + radius2 * bend);
                let line_phase = suv.y * ref_px.y / max(u.fx11.y, 1.0) * 2.0 * PI;
                suv.x = suv.x + sin(line_phase) * u.fx11.x * 0.0008;
            }
            let source_sample = fetch_sample(suv);
            col = apply_grade_effects(
                source_sample.rgb, lin, l, suv, ruv, ref_px, in.uv, tgt, u.geo1.w,
                transition_kind, transition_progress, current_grade_params()
            );
            output_source_alpha = source_sample.a;
        } else {
            // Recreate the base clip's pre-sampling warps as well. CRT
            // curvature and sine displacement happen before texture sampling.
            var base_suv = l;
            if (u.base_grade.fx4.x > 1.0) {
                base_suv = (floor(base_suv * ref_px / u.base_grade.fx4.x) + vec2<f32>(0.5, 0.5))
                    * u.base_grade.fx4.x / ref_px;
            }
            if (u.base_grade.fx9.x > 0.001) {
                let phase = base_suv.y * u.base_grade.fx9.y * 2.0 * PI
                    + u.geo1.w * u.base_grade.fx9.z * 2.0 * PI;
                base_suv.x = base_suv.x + sin(phase) * u.base_grade.fx9.x * ruv.x;
            }
            if (u.base_grade.fx11.x > 0.001) {
                let centered = base_suv - vec2<f32>(0.5, 0.5);
                let radius2 = dot(centered, centered);
                let bend = u.base_grade.fx11.z * u.base_grade.fx11.x * 0.34;
                base_suv = vec2<f32>(0.5, 0.5) + centered * (1.0 + radius2 * bend);
                let line_phase = base_suv.y * ref_px.y / max(u.base_grade.fx11.y, 1.0) * 2.0 * PI;
                base_suv.x = base_suv.x + sin(line_phase) * u.base_grade.fx11.x * 0.0008;
            }
            let base_sample = fetch_sample(base_suv);
            col = apply_grade_effects(
                base_sample.rgb, lin, l, base_suv, ruv, ref_px, in.uv, tgt, u.geo1.w,
                transition_kind, transition_progress, u.base_grade
            );
            output_source_alpha = base_sample.a;
        }
    } else {
        var sample_l = l;
        if (u.fx4.x > 1.0) {
            sample_l = (floor(sample_l * ref_px / u.fx4.x) + vec2<f32>(0.5, 0.5)) * u.fx4.x / ref_px;
        }
        var suv = sample_l;
        // Horizontal sine-wave displacement is measured in 1080p reference
        // pixels, so it stays visually consistent at proxy and export sizes.
        if (u.fx9.x > 0.001) {
            let phase = suv.y * u.fx9.y * 2.0 * PI + u.geo1.w * u.fx9.z * 2.0 * PI;
            suv.x = suv.x + sin(phase) * u.fx9.x * ruv.x;
        }
        // CRT barrel curvature is kept subtle and resolution independent.
        if (u.fx11.x > 0.001) {
            let centered = suv - vec2<f32>(0.5, 0.5);
            let radius2 = dot(centered, centered);
            let bend = u.fx11.z * u.fx11.x * 0.34;
            suv = vec2<f32>(0.5, 0.5) + centered * (1.0 + radius2 * bend);
            let line_phase = suv.y * ref_px.y / max(u.fx11.y, 1.0) * 2.0 * PI;
            suv.x = suv.x + sin(line_phase) * u.fx11.x * 0.0008;
        }
        let source_sample = fetch_sample(suv);
        col = apply_grade_effects(
            source_sample.rgb, lin, l, suv, ruv, ref_px, in.uv, tgt, u.geo1.w,
            transition_kind, transition_progress, current_grade_params()
        );
        output_source_alpha = source_sample.a;
    }

    // Incoming transition masks are evaluated on the GPU with the same
    // direction/progress metadata the timeline supplies to the old compositor.
    var transition_alpha = 1.0;
    if (transition_kind == 1 || transition_kind == 6 || transition_kind == 7 || transition_kind == 8) {
        transition_alpha = transition_progress;
    } else if (transition_kind == 5) {
        // Dip to black: hold the incoming shot hidden until the outgoing shot
        // has completed its fade to black, then reveal it from black.
        transition_alpha = smoothstep(0.5, 1.0, transition_progress);
    } else if (transition_kind == 2) {
        let axis = normalize(u.transition.xy + vec2<f32>(0.0001, 0.0001));
        let wipe_coord = clamp(0.5 + dot(l - vec2<f32>(0.5, 0.5), axis) * 0.70710678, 0.0, 1.0);
        transition_alpha = 1.0 - smoothstep(transition_progress - 0.015, transition_progress + 0.015, wipe_coord);
    } else if (transition_kind == 3) {
        // The normalized corner distance is 1.0. Expanding beyond that value
        // ensures the iris reaches every corner instead of remaining clipped.
        let radius = transition_progress * 1.05;
        let radial_distance = distance(l, vec2<f32>(0.5, 0.5)) * 1.41421356;
        transition_alpha = select(
            0.0,
            1.0 - smoothstep(radius - 0.015, radius + 0.015, radial_distance),
            transition_progress > 0.0
        );
    } else if (transition_kind == 9) {
        let checker_cell = floor(l * vec2<f32>(12.0, 8.0));
        let checker_index = checker_cell.x + checker_cell.y;
        let reveal_at = select(0.72, 0.28, (checker_index - 2.0 * floor(checker_index / 2.0)) < 1.0);
        transition_alpha = smoothstep(reveal_at - 0.035, reveal_at + 0.035, transition_progress);
    } else if (transition_kind == 13) {
        // Flash to white around the midpoint, then reveal the incoming clip.
        let flash = 1.0 - smoothstep(0.0, 0.16, abs(transition_progress - 0.5));
        col = mix(col, vec3<f32>(1.0, 1.0, 1.0), flash);
        transition_alpha = max(transition_progress, flash);
    }
    if (transition_kind == 10) {
        // Outgoing half of dip-to-black: stay opaque so the track below cannot
        // show through while the outgoing picture is being darkened.
        let blacken = smoothstep(0.0, 0.5, transition_progress);
        col = col * (1.0 - blacken);
    }
    // Preserve source alpha (notably transparent PNG layers) as well as the
    // geometric, crop, opacity and transition coverage.
    let alpha = output_source_alpha * coverage * crop_coverage * clamp(u.geo0.w, 0.0, 1.0) * transition_alpha;
    return vec4<f32>(col, alpha);
}


@group(1) @binding(0) var backdrop_texture: texture_2d<f32>;
@group(1) @binding(1) var backdrop_sampler: sampler;

fn blend_channel(base: f32, source: f32, mode: i32) -> f32 {
    switch mode {
        case 1: { return base * source; }                                      // Multiply
        case 2: { return min(base, source); }                                  // Darken
        case 3: { return max(base, source); }                                  // Lighten
        case 4: { return 1.0 - (1.0 - base) * (1.0 - source); }                // Screen
        case 5: {                                                              // Overlay
            return select(2.0 * base * source,
                          1.0 - 2.0 * (1.0 - base) * (1.0 - source), base >= 0.5);
        }
        case 6: {                                                              // Soft light
            let d = select(((16.0 * base - 12.0) * base + 4.0) * base, sqrt(max(base, 0.0)), base > 0.25);
            return select(base - (1.0 - 2.0 * source) * base * (1.0 - base),
                          base + (2.0 * source - 1.0) * (d - base), source >= 0.5);
        }
        case 7: {                                                              // Hard light
            return select(2.0 * base * source,
                          1.0 - 2.0 * (1.0 - base) * (1.0 - source), source >= 0.5);
        }
        case 8: { return abs(base - source); }                                 // Difference
        case 9: { return base + source - 2.0 * base * source; }                // Exclusion
        case 10: { return min(1.0, base + source); }                           // Add
        case 11: { return max(0.0, base - source); }                           // Subtract
        case 12: { return min(1.0, base / max(1.0 - source, 0.0001)); }         // Color dodge
        case 13: { return 1.0 - min(1.0, (1.0 - base) / max(source, 0.0001)); }// Color burn
        case 14: { return min(1.0, base + source); }                           // Linear dodge
        case 15: { return max(0.0, base + source - 1.0); }                      // Linear burn
        default: { return source; }                                            // Normal
    }
}

fn blend_rgb(base: vec3<f32>, source: vec3<f32>, mode: i32) -> vec3<f32> {
    return vec3<f32>(
        blend_channel(base.r, source.r, mode),
        blend_channel(base.g, source.g, mode),
        blend_channel(base.b, source.b, mode)
    );
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    return evaluate_layer(in);
}

@fragment
fn fs_composite(in: VertexOut) -> @location(0) vec4<f32> {
    let source = evaluate_layer(in);
    let backdrop = textureSample(backdrop_texture, backdrop_sampler, in.uv);
    if (source.a <= 0.00001) {
        return backdrop;
    }
    let mode = i32(round(u.fx2.y));
    let blend = blend_rgb(backdrop.rgb, source.rgb, mode);
    let alpha = clamp(source.a, 0.0, 1.0);
    let rgb = mix(backdrop.rgb, blend, alpha);
    let out_alpha = alpha + backdrop.a * (1.0 - alpha);
    return vec4<f32>(rgb, out_alpha);
}
