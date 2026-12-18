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
const ACES_RRT_ODT_SHADER: &str = r#"
struct EditUniforms {
    wb0: vec4<f32>,
    wb1: vec4<f32>,
    wb2: vec4<f32>,
    look0: vec4<f32>,
    look1: vec4<f32>,
    look2: vec4<f32>,
    luma: vec4<f32>,
    gain: f32,
    contrast_power: f32,
    saturation: f32,
    _pad: f32,
    tonal: vec4<f32>,
    levels: vec4<f32>,
    flags: vec4<f32>,
    hsl: array<vec4<f32>, 8>,
    curve_lut: array<vec4<f32>, 256>,
}

@group(0) @binding(0) var<uniform> edits: EditUniforms;
@group(0) @binding(1) var<storage, read> input: array<f32>;
@group(0) @binding(2) var<storage, read_write> output: array<f32>;

// ACES constants
const HALF_MIN: f32 = 6.103515625e-05;
const HALF_MAX: f32 = 65504.0;
const TINY: f32 = 1e-10;
const CONTRAST_PIVOT: f32 = 0.18;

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

fn sanitize(x: f32) -> f32 {
    if (x != x) {
        return 0.0;
    }
    if (abs(x) > HALF_MAX) {
        return select(0.0, HALF_MAX, x > 0.0);
    }
    return x;
}

fn smoothstep_clamped(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = clamp((x - edge0) / (edge1 - edge0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn log_encode_tone(v: f32) -> f32 {
    let ev = log2(max(v, 1e-6) / CONTRAST_PIVOT);
    return clamp((ev + 8.0) / 12.0, 0.0, 1.0);
}

fn log_decode_tone(t: f32) -> f32 {
    let ev = clamp(t, 0.0, 1.0) * 12.0 - 8.0;
    return CONTRAST_PIVOT * exp2(ev);
}

fn sample_curve_ch(ch: u32, x: f32) -> f32 {
    let f = clamp(x, 0.0, 1.0) * 255.0;
    let i = min(u32(f), 254u);
    let frac = f - f32(i);
    let a = edits.curve_lut[i][ch];
    let b = edits.curve_lut[i + 1u][ch];
    return a + (b - a) * frac;
}

fn apply_hsl(p: vec3<f32>, l: vec3<f32>) -> vec3<f32> {
    let y = dot(l, p);
    if (y <= 1e-6) {
        return p;
    }
    let mx = max(max(p.r, p.g), p.b);
    let mn = min(min(p.r, p.g), p.b);
    let rel_sat = (mx - mn) / max(mx, 1e-6);
    let gate = smoothstep_clamped(0.02, 0.12, rel_sat);
    if (gate <= 0.0) {
        return p;
    }
    var hue = (180.0 / 3.14159265) * atan2(sqrt(3.0) * (p.g - p.b), 2.0 * p.r - p.g - p.b);
    if (hue < 0.0) {
        hue += 360.0;
    }
    var idx_a: u32 = 7u;
    var idx_b: u32 = 0u;
    var span: f32 = 40.0;
    var local: f32 = hue - 320.0;
    if (hue < 30.0) {
        idx_a = 0u; idx_b = 1u; span = 30.0; local = hue;
    } else if (hue < 60.0) {
        idx_a = 1u; idx_b = 2u; span = 30.0; local = hue - 30.0;
    } else if (hue < 120.0) {
        idx_a = 2u; idx_b = 3u; span = 60.0; local = hue - 60.0;
    } else if (hue < 180.0) {
        idx_a = 3u; idx_b = 4u; span = 60.0; local = hue - 120.0;
    } else if (hue < 240.0) {
        idx_a = 4u; idx_b = 5u; span = 60.0; local = hue - 180.0;
    } else if (hue < 280.0) {
        idx_a = 5u; idx_b = 6u; span = 40.0; local = hue - 240.0;
    } else if (hue < 320.0) {
        idx_a = 6u; idx_b = 7u; span = 40.0; local = hue - 280.0;
    }
    let wb = 0.5 - 0.5 * cos(3.14159265 * (local / span));
    let wa = 1.0 - wb;
    let ra = edits.hsl[idx_a];
    let rb = edits.hsl[idx_b];
    let d_hue = (wa * ra.x + wb * rb.x) * gate;
    let d_sat = (wa * ra.y + wb * rb.y) * gate;
    let d_lum = (wa * ra.z + wb * rb.z) * gate;

    var c = p - vec3<f32>(y);
    if (abs(d_hue) > 1e-6) {
        let cos_a = cos(d_hue);
        let sin_a = sin(d_hue);
        let kx = 0.57735026;
        let k_dot_c = kx * (c.r + c.g + c.b);
        let cross_c = vec3<f32>(kx * (c.b - c.g), kx * (c.r - c.b), kx * (c.g - c.r));
        c = c * cos_a + cross_c * sin_a + vec3<f32>(kx * k_dot_c * (1.0 - cos_a));
        let dc_y = dot(l, c);
        c = c - vec3<f32>(dc_y);
    }
    let sat_scale = max(1.0 + d_sat, 0.0);
    let lum_scale = exp2(d_lum);
    return (vec3<f32>(y) + c * sat_scale) * lum_scale;
}

fn apply_edits(rgb_in: vec3<f32>) -> vec3<f32> {
    // Columns are CPU matrix rows so `v * m` matches Mat3f::transform.
    let wb = mat3x3<f32>(edits.wb0.xyz, edits.wb1.xyz, edits.wb2.xyz);
    var p = rgb_in * wb;
    p = p * edits.gain;
    let l = edits.luma.xyz;
    let highlights = edits.tonal.x;
    let shadows = edits.tonal.y;
    let whites = edits.tonal.z;
    let blacks = edits.tonal.w;
    if (highlights != 0.0 || shadows != 0.0 || whites != 0.0 || blacks != 0.0) {
        let y = dot(l, p);
        if (y > 1e-6) {
            let ev = log2(y / CONTRAST_PIVOT);
            let w_shadows = 1.0 - smoothstep_clamped(-3.5, 0.5, ev);
            let w_highlights = smoothstep_clamped(-0.5, 3.5, ev);
            let w_blacks = 1.0 - smoothstep_clamped(-5.5, -1.0, ev);
            let w_whites = smoothstep_clamped(1.0, 5.5, ev);
            let delta = (shadows * w_shadows + highlights * w_highlights + blacks * w_blacks + whites * w_whites) * 1.25;
            p = p * exp2(delta);
        }
    }
    if (edits.levels.w > 0.5) {
        let y = dot(l, p);
        if (y > 1e-6) {
            let t = log_encode_tone(y);
            let span = max(edits.levels.z - edits.levels.x, 0.02);
            let u = clamp((t - edits.levels.x) / span, 0.0, 1.0);
            var t2 = u;
            if (u > 0.0 && u < 1.0) {
                t2 = pow(u, 1.0 / edits.levels.y);
            }
            p = p * (log_decode_tone(t2) / y);
        }
    }
    if (edits.flags.x > 0.5) {
        let y = dot(l, p);
        if (y > 1e-6) {
            let t = log_encode_tone(y);
            let t2 = sample_curve_ch(0u, t);
            p = p * (log_decode_tone(t2) / y);
        }
    }
    if (edits.flags.y > 0.5) {
        if (p.r > 1e-6) { p.r = log_decode_tone(sample_curve_ch(1u, log_encode_tone(p.r))); }
        if (p.g > 1e-6) { p.g = log_decode_tone(sample_curve_ch(2u, log_encode_tone(p.g))); }
        if (p.b > 1e-6) { p.b = log_decode_tone(sample_curve_ch(3u, log_encode_tone(p.b))); }
    }
    if (edits.contrast_power != 1.0) {
        let y = dot(l, p);
        if (y > 1e-6) {
            let y2 = CONTRAST_PIVOT * pow(y / CONTRAST_PIVOT, edits.contrast_power);
            p = p * (y2 / y);
        }
    }
    if (edits.flags.z > 0.5) {
        p = apply_hsl(p, l);
    }
    if (edits.saturation != 1.0) {
        let y = dot(l, p);
        p = y + (p - y) * edits.saturation;
    }
    let look_m = mat3x3<f32>(edits.look0.xyz, edits.look1.xyz, edits.look2.xyz);
    p = p * look_m;
    return vec3<f32>(sanitize(p.r), sanitize(p.g), sanitize(p.b));
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) global_id: vec3<u32>) {
    let idx = global_id.x;
    if (idx * 3u >= arrayLength(&input)) {
        return;
    }

    let scene_ap1 = apply_edits(vec3<f32>(
        input[idx * 3u],
        input[idx * 3u + 1u],
        input[idx * 3u + 2u]
    ));

    let aces = scene_ap1 * AP1_2_AP0;
    let oces = rrt(aces);
    let display_ap1 = odt_front(oces);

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
