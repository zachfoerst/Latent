//! 8-band Hue / Saturation / Luminance adjustments for `latent-edit/v2`.
//!
//! Each of the 8 photographic colour bands (Red, Orange, Yellow, Green, Aqua, Blue, Purple,
//! Magenta) uses a smooth raised-cosine partition of unity across the hue circle so adjacent
//! bands blend with C¹ continuity and zero seams. Adjustments are chroma-gated near neutral
//! greys so neutral pixels never acquire colour casts.

use serde::{Deserialize, Serialize};

/// Number of HSL hue bands.
pub const HSL_BAND_COUNT: usize = 8;

/// Hue centres in degrees for the 8 bands (Red, Orange, Yellow, Green, Aqua, Blue, Purple, Magenta).
pub const HSL_CENTERS_DEG: [f32; HSL_BAND_COUNT] = [
    0.0, 30.0, 60.0, 120.0, 180.0, 240.0, 280.0, 320.0,
];

fn q(v: f32) -> f32 {
    ((v as f64 * 10_000.0).round() / 10_000.0) as f32
}

/// One HSL band's adjustments, each in `-100..+100`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HslBand {
    /// Hue shift (`-100..+100`, mapped to `±30°`).
    pub hue: f32,
    /// Saturation shift (`-100..+100`, `-100` desaturates that band completely).
    pub saturation: f32,
    /// Luminance shift (`-100..+100`, mapped to `±0.75 EV`).
    pub luminance: f32,
}

impl HslBand {
    /// Clamp into `-100..+100` and quantise.
    pub fn sanitised(self) -> Self {
        let s = |v: f32| if v.is_finite() { q(v.clamp(-100.0, 100.0)) } else { 0.0 };
        HslBand {
            hue: s(self.hue),
            saturation: s(self.saturation),
            luminance: s(self.luminance),
        }
    }

    /// True when all three sliders are zero.
    pub fn is_neutral(&self) -> bool {
        self.hue == 0.0 && self.saturation == 0.0 && self.luminance == 0.0
    }
}

/// Named index into the 8 HSL bands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HslColor {
    /// 0°
    Red = 0,
    /// 30°
    Orange = 1,
    /// 60°
    Yellow = 2,
    /// 120°
    Green = 3,
    /// 180°
    Aqua = 4,
    /// 240°
    Blue = 5,
    /// 280°
    Purple = 6,
    /// 320°
    Magenta = 7,
}

impl HslColor {
    /// All 8 colours in hue order.
    pub const ALL: [HslColor; HSL_BAND_COUNT] = [
        HslColor::Red,
        HslColor::Orange,
        HslColor::Yellow,
        HslColor::Green,
        HslColor::Aqua,
        HslColor::Blue,
        HslColor::Purple,
        HslColor::Magenta,
    ];

    /// Lowercase wire name.
    pub fn name(self) -> &'static str {
        match self {
            HslColor::Red => "red",
            HslColor::Orange => "orange",
            HslColor::Yellow => "yellow",
            HslColor::Green => "green",
            HslColor::Aqua => "aqua",
            HslColor::Blue => "blue",
            HslColor::Purple => "purple",
            HslColor::Magenta => "magenta",
        }
    }

    /// Parse a band name (case-insensitive).
    pub fn parse(name: &str) -> Option<HslColor> {
        let lower = name.trim().to_ascii_lowercase();
        HslColor::ALL.into_iter().find(|c| c.name() == lower)
    }
}

/// Complete 8-band HSL adjustment block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HslAdjustments {
    /// Red band (0°).
    pub red: HslBand,
    /// Orange band (30°).
    pub orange: HslBand,
    /// Yellow band (60°).
    pub yellow: HslBand,
    /// Green band (120°).
    pub green: HslBand,
    /// Aqua / Cyan band (180°).
    pub aqua: HslBand,
    /// Blue band (240°).
    pub blue: HslBand,
    /// Purple band (280°).
    pub purple: HslBand,
    /// Magenta band (320°).
    pub magenta: HslBand,
}

impl HslAdjustments {
    /// Return a sanitised copy.
    pub fn sanitised(self) -> Self {
        HslAdjustments {
            red: self.red.sanitised(),
            orange: self.orange.sanitised(),
            yellow: self.yellow.sanitised(),
            green: self.green.sanitised(),
            aqua: self.aqua.sanitised(),
            blue: self.blue.sanitised(),
            purple: self.purple.sanitised(),
            magenta: self.magenta.sanitised(),
        }
    }

    /// True when every band is zero.
    pub fn is_neutral(&self) -> bool {
        self.as_array().iter().all(HslBand::is_neutral)
    }

    /// Borrow all 8 bands in canonical hue order.
    pub fn as_array(&self) -> [HslBand; HSL_BAND_COUNT] {
        [
            self.red,
            self.orange,
            self.yellow,
            self.green,
            self.aqua,
            self.blue,
            self.purple,
            self.magenta,
        ]
    }

    /// Mutable access to one band by [`HslColor`].
    pub fn band_mut(&mut self, c: HslColor) -> &mut HslBand {
        match c {
            HslColor::Red => &mut self.red,
            HslColor::Orange => &mut self.orange,
            HslColor::Yellow => &mut self.yellow,
            HslColor::Green => &mut self.green,
            HslColor::Aqua => &mut self.aqua,
            HslColor::Blue => &mut self.blue,
            HslColor::Purple => &mut self.purple,
            HslColor::Magenta => &mut self.magenta,
        }
    }

    /// Pack into 8 `[hue_rad, sat_delta, lum_stops, 0.0]` vectors for CPU and GPU uniforms.
    pub fn to_uniform_rows(&self) -> [[f32; 4]; HSL_BAND_COUNT] {
        let bands = self.as_array();
        let mut out = [[0.0f32; 4]; HSL_BAND_COUNT];
        for i in 0..HSL_BAND_COUNT {
            let deg = (bands[i].hue / 100.0) * 30.0;
            out[i] = [
                deg.to_radians(),
                bands[i].saturation / 100.0,
                (bands[i].luminance / 100.0) * 0.75,
                0.0,
            ];
        }
        out
    }
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Apply packed 8-band HSL uniform rows to one scene-linear AP1 pixel `p`.
///
/// Matches the WGSL `apply_hsl` implementation line for line.
#[inline]
pub fn apply_hsl_pixel(p: [f32; 3], luma: [f32; 3], rows: &[[f32; 4]; HSL_BAND_COUNT]) -> [f32; 3] {
    let y = luma[0] * p[0] + luma[1] * p[1] + luma[2] * p[2];
    if y <= 1e-6 {
        return p;
    }
    let mx = p[0].max(p[1]).max(p[2]);
    let mn = p[0].min(p[1]).min(p[2]);
    let chroma = mx - mn;
    let rel_sat = chroma / mx.max(1e-6);
    let gate = smoothstep(0.02, 0.12, rel_sat);
    if gate <= 0.0 {
        return p;
    }

    // Hue angle in degrees [0, 360), matching HSV / standard opponent wheel.
    let mut hue = (180.0 / std::f32::consts::PI)
        * (3.0f32.sqrt() * (p[1] - p[2])).atan2(2.0 * p[0] - p[1] - p[2]);
    if hue < 0.0 {
        hue += 360.0;
    }

    // Locate the pair of neighbouring centres bracketing `hue` and interpolate with a
    // raised-cosine weight (partition of unity across all 8 bands).
    let (idx_a, idx_b, span, local) = if hue < 30.0 {
        (0usize, 1usize, 30.0f32, hue)
    } else if hue < 60.0 {
        (1, 2, 30.0, hue - 30.0)
    } else if hue < 120.0 {
        (2, 3, 60.0, hue - 60.0)
    } else if hue < 180.0 {
        (3, 4, 60.0, hue - 120.0)
    } else if hue < 240.0 {
        (4, 5, 60.0, hue - 180.0)
    } else if hue < 280.0 {
        (5, 6, 40.0, hue - 240.0)
    } else if hue < 320.0 {
        (6, 7, 40.0, hue - 280.0)
    } else {
        (7, 0, 40.0, hue - 320.0)
    };
    let wb = 0.5 - 0.5 * (std::f32::consts::PI * (local / span)).cos();
    let wa = 1.0 - wb;

    let d_hue = (wa * rows[idx_a][0] + wb * rows[idx_b][0]) * gate;
    let d_sat = (wa * rows[idx_a][1] + wb * rows[idx_b][1]) * gate;
    let d_lum = (wa * rows[idx_a][2] + wb * rows[idx_b][2]) * gate;

    let mut c = [p[0] - y, p[1] - y, p[2] - y];

    // Rotate chroma around the achromatic axis k = (1, 1, 1) / sqrt(3) via Rodrigues' formula.
    if d_hue.abs() > 1e-6 {
        let cos_a = d_hue.cos();
        let sin_a = d_hue.sin();
        let inv_s3 = 0.577_350_26f32;
        let kx = inv_s3;
        let k_dot_c = kx * (c[0] + c[1] + c[2]);
        let cross = [
            kx * (c[2] - c[1]),
            kx * (c[0] - c[2]),
            kx * (c[1] - c[0]),
        ];
        let one_m_cos = 1.0 - cos_a;
        c = [
            c[0] * cos_a + cross[0] * sin_a + kx * k_dot_c * one_m_cos,
            c[1] * cos_a + cross[1] * sin_a + kx * k_dot_c * one_m_cos,
            c[2] * cos_a + cross[2] * sin_a + kx * k_dot_c * one_m_cos,
        ];
        // Re-centre to preserve AP1 luminance exactly.
        let dc_y = luma[0] * c[0] + luma[1] * c[1] + luma[2] * c[2];
        c[0] -= dc_y;
        c[1] -= dc_y;
        c[2] -= dc_y;
    }

    let sat_scale = (1.0 + d_sat).max(0.0);
    let lum_scale = d_lum.exp2();
    [
        (y + c[0] * sat_scale) * lum_scale,
        (y + c[1] * sat_scale) * lum_scale,
        (y + c[2] * sat_scale) * lum_scale,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsl_leaves_neutral_grey_untouched_even_at_extremes() {
        let mut hsl = HslAdjustments::default();
        for c in HslColor::ALL {
            *hsl.band_mut(c) = HslBand { hue: 100.0, saturation: 100.0, luminance: 100.0 };
        }
        let rows = hsl.to_uniform_rows();
        let luma = latent_color::acescg_luma();
        let p = [0.18f32, 0.18, 0.18];
        let out = apply_hsl_pixel(p, luma, &rows);
        assert_eq!(out, p);
    }

    #[test]
    fn red_band_desaturates_red_without_affecting_blue() {
        let mut hsl = HslAdjustments::default();
        hsl.red.saturation = -100.0;
        let rows = hsl.to_uniform_rows();
        let luma = latent_color::acescg_luma();

        let red = [0.5f32, 0.05, 0.05];
        let red_out = apply_hsl_pixel(red, luma, &rows);
        assert!((red_out[0] - red_out[1]).abs() < 1e-4 && (red_out[1] - red_out[2]).abs() < 1e-4);

        let blue = [0.05f32, 0.05, 0.5];
        let blue_out = apply_hsl_pixel(blue, luma, &rows);
        for i in 0..3 {
            assert!((blue_out[i] - blue[i]).abs() < 1e-5);
        }
    }
}
