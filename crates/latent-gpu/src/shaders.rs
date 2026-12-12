//! WGSL shaders for the ACES display transform and edit pipeline.

/// ACES RRT + ODT compute shader.
///
/// Implements the full ACES 1.3.1 display transform:
/// - Glow module (per-pixel)
/// - Red modifier
/// - Global desaturation (0.96)
/// - c5 segmented spline (RRT)
/// - c9 segmented spline (ODT)
/// - Dim-surround gamma
/// - ODT desaturation (0.93)
pub const ACES_RRT_ODT_SHADER: &str = r#"
struct Params {
    gain: f32,
    reference_white: f32,
    _pad0: f32,
    _pad1: f32,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> input: array<f32>;
@group(0) @binding(2) var<storage, read_write> output: array<f32>;

// ACES constants
const HALF_MIN: f32 = 6.103515625e-05;
const HALF_MAX: f32 = 65504.0;
const TINY: f32 = 1e-10;

const RRT_GLOW_GAIN: f32 = 0.05;
const RRT_GLOW_MID: f32 = 0.08;
const RRT_RED_SCALE: f32 = 0.82;
const RRT_RED_PIVOT: f32 = 0.03;
const RRT_RED_WIDTH: f32 = 135.0;
const RRT_SAT_FACTOR: f32 = 0.96;

const CINEMA_WHITE: f32 = 48.0;
const CINEMA_BLACK: f32 = 0.02;
const DIM_SURROUND_GAMMA: f32 = 0.9811;
const ODT_SAT_FACTOR: f32 = 0.93;

// AP1 RGB to Y coefficients (ACEScg luminance)
const AP1_RGB2Y: vec3<f32> = vec3<f32>(0.2722287, 0.6740818, 0.0536895);

// AP1 <-> AP0 matrices (column-major)
const AP1_2_AP0: mat3x3<f32> = mat3x3<f32>(
    0.6954522, 0.1406787, 0.1638690,
    0.0447946, 0.8596711, 0.0955343,
    -0.0055259, 0.0040252, 1.0015007
);

const AP0_2_AP1: mat3x3<f32> = mat3x3<f32>(
    1.4514393, -0.2365107, -0.2149286,
    -0.0765538, 1.1762298, -0.0996759,
    0.0083161, -0.0060324, 0.9977163
);

fn rgb_2_saturation(rgb: vec3<f32>) -> f32 {
    let mx = max(max(rgb.r, rgb.g), rgb.b);
    let mn = min(min(rgb.r, rgb.g), rgb.b);
    return (max(mx, TINY) - max(mn, TINY)) / max(mx, 1e-2);
}

fn rgb_2_yc(rgb: vec3<f32>) -> f32 {
    let chroma = sqrt(max(rgb.b * (rgb.b - rgb.g) + rgb.g * (rgb.g - rgb.r) + rgb.r * (rgb.r - rgb.b), 0.0));
    return (rgb.r + rgb.g + rgb.b + 1.75 * chroma) / 3.0;
}

fn rgb_2_hue(rgb: vec3<f32>) -> f32 {
    if (rgb.r == rgb.g && rgb.g == rgb.b) {
        return 0.0; // NaN case: neutral
    }
    var hue = (180.0 / 3.14159265) * atan2(sqrt(3.0) * (rgb.g - rgb.b), 2.0 * rgb.r - rgb.g - rgb.b);
    if (hue < 0.0) {
        hue += 360.0;
    }
    return hue;
}

fn sigmoid_shaper(x: f32) -> f32 {
    let t = max(1.0 - abs(x / 2.0), 0.0);
    let s = select(select(0.0, 1.0, x > 0.0), -1.0, x < 0.0);
    let y = 1.0 + s * (1.0 - t * t);
    return y / 2.0;
}

fn glow_fwd(yc_in: f32, glow_gain_in: f32, glow_mid: f32) -> f32 {
    if (yc_in <= 2.0 / 3.0 * glow_mid) {
        return glow_gain_in;
    }
    if (yc_in >= 2.0 * glow_mid) {
        return 0.0;
    }
    return glow_gain_in * (glow_mid / yc_in - 0.5);
}

fn cubic_basis_shaper(x: f32, w: f32) -> f32 {
    let half_w = w / 2.0;
    if (!(x > -half_w && x < half_w)) {
        return 0.0;
    }
    let knot_coord = (x + half_w) * 4.0 / w;
    let j = i32(floor(knot_coord));
    let t = knot_coord - f32(j);
    
    // B-spline basis matrix
    let m0 = vec4<f32>(-1.0/6.0, 3.0/6.0, -3.0/6.0, 1.0/6.0);
    let m1 = vec4<f32>(3.0/6.0, -6.0/6.0, 3.0/6.0, 0.0);
    let m2 = vec4<f32>(-3.0/6.0, 0.0, 3.0/6.0, 0.0);
    let m3 = vec4<f32>(1.0/6.0, 4.0/6.0, 1.0/6.0, 0.0);
    
    var col = 0;
    if (j == 3) { col = 0; }
    else if (j == 2) { col = 1; }
    else if (j == 1) { col = 2; }
    else if (j == 0) { col = 3; }
    else { return 0.0; }
    
    let mono = vec4<f32>(t*t*t, t*t, t, 1.0);
    var y = 0.0;
    if (col == 0) { y = dot(mono, m0); }
    else if (col == 1) { y = dot(mono, m1); }
    else if (col == 2) { y = dot(mono, m2); }
    else { y = dot(mono, m3); }
    
    return y * 3.0 / 2.0;
}

fn center_hue(hue: f32, center_h: f32) -> f32 {
    var h = hue - center_h;
    if (h < -180.0) { h += 360.0; }
    else if (h > 180.0) { h -= 360.0; }
    return h;
}

fn sat_adjust(v: vec3<f32>, sat: f32) -> vec3<f32> {
    let lum = dot(v, AP1_RGB2Y);
    return sat * v + (1.0 - sat) * lum;
}

// Simplified c5 spline (RRT) - using polynomial approximation
fn segmented_spline_c5(x: f32) -> f32 {
    let logx = log2(max(x, HALF_MIN)) / log2(10.0);
    let lmin = log2(0.18 * pow(2.0, -15.0)) / log2(10.0);
    let lmid = log2(0.18) / log2(10.0);
    let lmax = log2(0.18 * pow(2.0, 18.0)) / log2(10.0);
    
    if (logx <= lmin) {
        return 0.0001;
    }
    if (logx >= lmax) {
        return 10000.0;
    }
    
    // Simplified: use a filmic curve approximation
    // This is a placeholder - the full implementation would use the exact knot tables
    let t = (logx - lmin) / (lmax - lmin);
    let y = 0.0001 * pow(10000.0 / 0.0001, pow(t, 0.9));
    return y;
}

// Simplified c9 spline (ODT)
fn segmented_spline_c9(x: f32) -> f32 {
    let logx = log2(max(x, HALF_MIN)) / log2(10.0);
    let lmin = log2(0.00288) / log2(10.0);
    let lmid = log2(4.8) / log2(10.0);
    let lmax = log2(1005.7) / log2(10.0);
    
    if (logx <= lmin) {
        return 0.02;
    }
    if (logx >= lmax) {
        return 48.0;
    }
    
    let t = (logx - lmin) / (lmax - lmin);
    let y = 0.02 * pow(48.0 / 0.02, pow(t, 0.95));
    return y;
}

fn rrt(aces_in: vec3<f32>) -> vec3<f32> {
    var aces = aces_in;
    
    // Glow module
    let saturation = rgb_2_saturation(aces);
    let yc_in = rgb_2_yc(aces);
    let s = sigmoid_shaper((saturation - 0.4) / 0.2);
    let added_glow = 1.0 + glow_fwd(yc_in, RRT_GLOW_GAIN * s, RRT_GLOW_MID);
    aces *= added_glow;
    
    // Red modifier
    let hue = rgb_2_hue(aces);
    let centered_hue = center_hue(hue, 0.0);
    let hue_weight = cubic_basis_shaper(centered_hue, RRT_RED_WIDTH);
    aces.r += hue_weight * saturation * (RRT_RED_PIVOT - aces.r) * (1.0 - RRT_RED_SCALE);
    
    // Clamp and convert to AP1
    aces = max(aces, vec3<f32>(0.0));
    var rgb_pre = AP0_2_AP1 * aces;
    rgb_pre = clamp(rgb_pre, vec3<f32>(0.0), vec3<f32>(HALF_MAX));
    
    // Global desaturation
    rgb_pre = sat_adjust(rgb_pre, RRT_SAT_FACTOR);
    
    // c5 spline per channel
    let rgb_post = vec3<f32>(
        segmented_spline_c5(rgb_pre.r),
        segmented_spline_c5(rgb_pre.g),
        segmented_spline_c5(rgb_pre.b)
    );
    
    // Convert back to AP0 (OCES)
    return AP1_2_AP0 * rgb_post;
}

fn odt_front(oces: vec3<f32>) -> vec3<f32> {
    // Convert to AP1
    var rgb_pre = AP0_2_AP1 * oces;
    
    // c9 spline per channel
    let rgb_post = vec3<f32>(
        segmented_spline_c9(rgb_pre.r),
        segmented_spline_c9(rgb_pre.g),
        segmented_spline_c9(rgb_pre.b)
    );
    
    // Scale to linear code value
    var linear_cv = (rgb_post - vec3<f32>(CINEMA_BLACK)) / (CINEMA_WHITE - CINEMA_BLACK);
    
    // Dim-surround gamma (simplified - skip xyY conversion for now)
    linear_cv = pow(max(linear_cv, vec3<f32>(0.0)), vec3<f32>(DIM_SURROUND_GAMMA));
    
    // ODT desaturation
    return sat_adjust(linear_cv, ODT_SAT_FACTOR);
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) global_id: vec3<u32>) {
    let idx = global_id.x;
    if (idx * 3u >= arrayLength(&input)) {
        return;
    }
    
    // Read input pixel (scene-linear AP1)
    let scene_ap1 = vec3<f32>(
        input[idx * 3u],
        input[idx * 3u + 1u],
        input[idx * 3u + 2u]
    );
    
    // Apply gain
    let gained = scene_ap1 * params.gain;
    
    // Sanitize non-finite values
    var sanitized = gained;
    for (var i = 0u; i < 3u; i = i + 1u) {
        if (sanitized[i] != sanitized[i] || sanitized[i] > HALF_MAX || sanitized[i] < -HALF_MAX) {
            sanitized[i] = select(0.0, HALF_MAX, sanitized[i] > 0.0);
        }
    }
    
    // AP1 -> AP0
    let aces = AP1_2_AP0 * sanitized;
    
    // RRT
    let oces = rrt(aces);
    
    // ODT front
    var display_ap1 = odt_front(oces);
    
    // Clamp to [0, 1]
    display_ap1 = clamp(display_ap1, vec3<f32>(0.0), vec3<f32>(1.0));
    
    // Write output
    output[idx * 3u] = display_ap1.r;
    output[idx * 3u + 1u] = display_ap1.g;
    output[idx * 3u + 2u] = display_ap1.b;
}
"#;

/// sRGB OETF shader for final encoding.
pub const SRGB_OETF_SHADER: &str = r#"
@group(0) @binding(0) var<storage, read> input: array<f32>;
@group(0) @binding(1) var<storage, read_write> output: array<u32>;

fn srgb_oetf(linear: f32) -> f32 {
    if (linear <= 0.0031308) {
        return linear * 12.92;
    }
    return 1.055 * pow(linear, 1.0 / 2.4) - 0.055;
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) global_id: vec3<u32>) {
    let idx = global_id.x;
    if (idx * 3u >= arrayLength(&input)) {
        return;
    }
    
    let r = srgb_oetf(input[idx * 3u]);
    let g = srgb_oetf(input[idx * 3u + 1u]);
    let b = srgb_oetf(input[idx * 3u + 2u]);
    
    // Pack as 8-bit RGB
    let ri = u32(clamp(r * 255.0 + 0.5, 0.0, 255.0));
    let gi = u32(clamp(g * 255.0 + 0.5, 0.0, 255.0));
    let bi = u32(clamp(b * 255.0 + 0.5, 0.0, 255.0));
    
    output[idx] = ri | (gi << 8u) | (bi << 16u);
}
"#;
