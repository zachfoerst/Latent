//! WGSL shaders for the ACES display transform and edit pipeline.

/// EditKernel compute shader (mirrors `latent_edit::EditKernel::process_scene_row`).
///
/// Uniforms: WB matrix as three padded `vec4` rows (CPU rows → WGSL columns), gain,
/// contrast_power, saturation, and ACEScg luma. Contrast pivot is 0.18.
pub const EDIT_KERNEL_SHADER: &str = r#"
struct EditUniforms {
    wb0: vec4<f32>,
    wb1: vec4<f32>,
    wb2: vec4<f32>,
    gain: f32,
    contrast_power: f32,
    saturation: f32,
    _pad: f32,
    luma: vec4<f32>,
};

@group(0) @binding(0) var<uniform> uniforms: EditUniforms;
@group(0) @binding(1) var<storage, read> input: array<f32>;
@group(0) @binding(2) var<storage, read_write> output: array<f32>;

const CONTRAST_PIVOT: f32 = 0.18;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) global_id: vec3<u32>) {
    let idx = global_id.x;
    if (idx * 3u >= arrayLength(&input)) {
        return;
    }

    var p = vec3<f32>(
        input[idx * 3u],
        input[idx * 3u + 1u],
        input[idx * 3u + 2u]
    );

    // CPU Mat3f rows stored as WGSL columns; multiply on the left by RGB.
    let wb = mat3x3<f32>(uniforms.wb0.xyz, uniforms.wb1.xyz, uniforms.wb2.xyz);
    p = p * wb;

    p *= uniforms.gain;

    if (uniforms.contrast_power != 1.0) {
        let y = dot(p, uniforms.luma.xyz);
        if (y > 1e-6) {
            let y2 = CONTRAST_PIVOT * pow(y / CONTRAST_PIVOT, uniforms.contrast_power);
            let k = y2 / y;
            p *= k;
        }
    }

    if (uniforms.saturation != 1.0) {
        let y = dot(p, uniforms.luma.xyz);
        p = vec3<f32>(y) + (p - vec3<f32>(y)) * uniforms.saturation;
    }

    output[idx * 3u] = p.r;
    output[idx * 3u + 1u] = p.g;
    output[idx * 3u + 2u] = p.b;
}
"#;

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
const ACES_RRT_ODT_SHADER: &str = r#"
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

// AP1 <-> AP0 matrices (CPU rows stored as WGSL columns, multiply on the left by RGB)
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
    
    if (j < 0 || j > 3) { return 0.0; }
    let col = 3 - j;
    let y = t*t*t*m0[col] + t*t*m1[col] + t*m2[col] + m3[col];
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

// CTL quadratic segments. CPU-derived knots and coefficients are appended at creation.
fn segment(c: vec3f, t: f32) -> f32 {
    return t*t * (0.5*c.x - c.y + 0.5*c.z) + t*(c.y-c.x) + 0.5*(c.x+c.y);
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
    var rgb_pre = aces * AP0_2_AP1;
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
    return rgb_post * AP1_2_AP0;
}

fn odt_front(oces: vec3<f32>) -> vec3<f32> {
    // Convert to AP1
    var rgb_pre = oces * AP0_2_AP1;
    
    // c9 spline per channel
    let rgb_post = vec3<f32>(
        segmented_spline_c9(rgb_pre.r),
        segmented_spline_c9(rgb_pre.g),
        segmented_spline_c9(rgb_pre.b)
    );
    
    // Scale to linear code value
    var linear_cv = (rgb_post - vec3<f32>(CINEMA_BLACK)) / (CINEMA_WHITE - CINEMA_BLACK);
    
    // Preserve xy while raising Y to the surround gamma. Scaling XYZ by
    // Y_new/Y commutes with the linear AP1 matrix.
    let luminance = dot(linear_cv, AP1_RGB2Y);
    if (luminance <= 0.0) { return vec3f(0.0); }
    linear_cv *= pow(luminance, DIM_SURROUND_GAMMA) / luminance;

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
    
    // AP1 -> AP0
    let aces = scene_ap1 * AP1_2_AP0;
    
    // RRT
    let oces = rrt(aces);
    
    // ODT front
    var display_ap1 = odt_front(oces);
    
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

/// Use the reference transform's coefficients and c5-derived ODT breakpoints.
pub fn aces_shader() -> String {
    use latent_color::aces::{
        segmented_spline_c5_fwd as c5, ODT_COEFS_HIGH, ODT_COEFS_LOW, RRT_COEFS_HIGH, RRT_COEFS_LOW,
    };
    let mut source = ACES_RRT_ODT_SHADER.to_owned();
    for (name, low, high, points, floor, ceiling, slope) in [
        (
            "c5",
            &RRT_COEFS_LOW[..],
            &RRT_COEFS_HIGH[..],
            [0.18 * 2f32.powi(-15), 0.18, 0.18 * 2f32.powi(18)],
            0.0001f32,
            10000f32,
            0.0f32,
        ),
        (
            "c9",
            &ODT_COEFS_LOW[..],
            &ODT_COEFS_HIGH[..],
            [-6.5f32, 0., 6.5].map(|e| c5(0.18 * 2f32.powf(e))),
            0.02,
            48.,
            0.04,
        ),
    ] {
        let [a, b, c] = points.map(f32::log10);
        let n = low.len();
        let scale = (n - 3) as f32;
        let coefficients = |values: &[f32]| {
            values
                .iter()
                .map(|v| format!("{v:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        source.push_str(&format!(
            r#"
fn segmented_spline_{name}(x: f32) -> f32 {{
    let lx = log2(max(x, HALF_MIN)) * 0.30102999566;
    if (lx <= {a:?}) {{ return {floor:?}; }}
    if (lx >= {c:?}) {{ return pow(10.0, lx * {slope:?} + {intercept:?}); }}
    var table = array<f32, {n}>({lo});
    var k = {scale:?} * (lx - {a:?}) * {inv_lo:?};
    if (lx >= {b:?}) {{
        table = array<f32, {n}>({hi});
        k = {scale:?} * (lx - {b:?}) * {inv_hi:?};
    }}
    let j = min(u32(k), {last}u);
    return pow(10.0, segment(vec3f(table[j], table[j+1u], table[j+2u]), k - f32(j)));
}}
"#,
            intercept = ceiling.log10() - slope * c,
            lo = coefficients(low),
            hi = coefficients(high),
            inv_lo = 1.0 / (b - a),
            inv_hi = 1.0 / (c - b),
            last = n - 3
        ));
    }
    source
}
