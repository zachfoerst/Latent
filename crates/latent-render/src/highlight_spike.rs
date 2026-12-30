//! Measurements for the RAW-domain highlight reconstruction spike.
//!
//! Two kinds of evidence, because the first alone is circular (reconstruction borrows its
//! colour from the same neighbours it is compared with):
//!
//! * **Neighbour error**: how far each area with one or two saturated channels is from the
//!   colour of nearby unsaturated highlights.
//! * **Held-out error**: the file is decoded as if the sensor saturated a stop or so
//!   earlier, and the result is compared with the values the sensor really measured.
//!
//! Colour error is the CIE a*b* distance after scaling both colours to the same luminance
//! ([`COMPARE_Y`]), so brightness differences do not count as colour error.

use std::fmt;
use std::path::Path;

use latent_color::{acescg_to_xyz, prophoto_to_acescg, Mat3f, ACES_D60_XYZ};
use latent_core::error::Result;
use latent_raw::{
    DecodeOptions, DecodedRaw, HighlightMode, HighlightStrategy, RawFile, RawHighlightParams,
    RawHighlightReport,
};

/// Luminance both colours are scaled to before comparing (L* about 76).
const COMPARE_Y: f32 = 0.5;
/// Tile edge, in pixels, for local reference colours.
const TILE: usize = 16;
/// Tiles either side of a pixel's own that contribute to its reference colour.
const REACH: usize = 2;
/// Unsaturated bright pixels a reference needs before it is trusted.
const MIN_REFERENCE_PIXELS: f32 = 64.0;
/// Luminance range of reference pixels, relative to the default decode's white. The lower
/// bound keeps dark foreground beside a bright sky out of the reference.
const REFERENCE_MIN_Y: f32 = 0.35;
/// Simulated saturation levels for the held-out test.
const HELD_OUT: [f32; 2] = [0.7, 0.5];

/// Mean error against unsaturated neighbours for one decode.
#[derive(Clone, Debug)]
pub struct NeighbourRow {
    /// Decode under test.
    pub name: &'static str,
    /// Mean colour error where one or two channels are saturated.
    pub partial: f64,
    /// Mean colour error where all three are saturated.
    pub full: f64,
    /// Pixels with a channel at the top of the decoder's 16-bit range.
    pub at_ceiling: u64,
}

/// Mean error against measured values for one decode and one simulated saturation level.
#[derive(Clone, Debug)]
pub struct HeldOutRow {
    /// Simulated saturation as a fraction of the real level.
    pub level: f32,
    /// Decode under test.
    pub name: &'static str,
    /// Saturated channels (1..=3).
    pub channels: usize,
    /// Pixels compared.
    pub pixels: u64,
    /// Mean colour error.
    pub colour: f64,
    /// Mean absolute luminance error in stops.
    pub stops: f64,
    /// Mean signed luminance error in stops (negative is too dark).
    pub bias: f64,
}

/// Everything measured on one file.
#[derive(Clone, Debug)]
pub struct SpikeReport {
    /// File name only.
    pub file: String,
    /// What the RAW stage saw.
    pub raw: RawHighlightReport,
    /// Pixels in the decoded frame.
    pub pixels: u64,
    /// Pixels by number of saturated channels (0..=3).
    pub by_channels: [u64; 4],
    /// Pixels with a trusted reference colour: partly, fully saturated.
    pub referenced: [u64; 2],
    /// Neighbour comparison per decode.
    pub neighbours: Vec<NeighbourRow>,
    /// Held-out comparison.
    pub held_out: Vec<HeldOutRow>,
    /// Decode time: default clip, RAW reconstruction.
    pub decode_seconds: [f64; 2],
}

/// Decoded samples viewed as scene-linear light on the default decode's scale.
struct Scene {
    decoded: DecodedRaw,
    matrix: Mat3f,
    to_xyz: Mat3f,
    scale: f32,
}

impl Scene {
    fn new(decoded: DecodedRaw, scale: f32) -> Self {
        Scene {
            decoded,
            matrix: prophoto_to_acescg().to_f32(),
            to_xyz: acescg_to_xyz().to_f32(),
            scale: scale / 65535.0,
        }
    }

    fn ap1(&self, i: usize) -> [f32; 3] {
        let p = &self.decoded.data[i * 3..i * 3 + 3];
        self.matrix.transform([p[0], p[1], p[2]].map(|v| v as f32 * self.scale))
    }

    fn xyz(&self, i: usize) -> [f32; 3] {
        self.to_xyz.transform(self.ap1(i))
    }

    fn at_ceiling(&self) -> u64 {
        self.decoded.data.chunks_exact(3).filter(|p| p.contains(&u16::MAX)).count() as u64
    }
}

/// a*b* of an XYZ colour after scaling it to [`COMPARE_Y`].
fn ab(xyz: [f32; 3]) -> Option<[f32; 2]> {
    if xyz[1] <= 1e-6 {
        return None;
    }
    let k = COMPARE_Y / xyz[1];
    let f = |v: f32, white: f64| {
        let t = v * k / white as f32;
        if t > 0.008856 { t.cbrt() } else { 7.787 * t + 16.0 / 116.0 }
    };
    let white = ACES_D60_XYZ;
    let (x, y, z) = (f(xyz[0], white[0]), f(xyz[1], white[1]), f(xyz[2], white[2]));
    Some([500.0 * (x - y), 200.0 * (y - z)])
}

fn distance(a: [f32; 2], b: [f32; 2]) -> f64 {
    f64::from((a[0] - b[0]).hypot(a[1] - b[1]))
}

/// Saturation bits of the quad under pixel `(x, y)`.
fn bits(raw: &RawHighlightReport, x: usize, y: usize) -> u8 {
    raw.mask[(y / 2).min(raw.quads_high - 1) * raw.quads_wide + (x / 2).min(raw.quads_wide - 1)]
}

/// All bits set in the 3x3 quads around pixel `(x, y)`: demosaicing mixes that far.
fn bits_around(raw: &RawHighlightReport, x: usize, y: usize) -> u8 {
    let (qx, qy) = ((x / 2).min(raw.quads_wide - 1), (y / 2).min(raw.quads_high - 1));
    let mut all = 0;
    for ny in qy.saturating_sub(1)..=(qy + 1).min(raw.quads_high - 1) {
        for nx in qx.saturating_sub(1)..=(qx + 1).min(raw.quads_wide - 1) {
            all |= raw.mask[ny * raw.quads_wide + nx];
        }
    }
    all
}

/// Mean XYZ of nearby unsaturated highlights per tile, or `None` where there are too few.
fn references(scene: &Scene, raw: &RawHighlightReport) -> (Vec<Option<[f32; 2]>>, usize) {
    let (w, h) = (scene.decoded.width as usize, scene.decoded.height as usize);
    let (tw, th) = (w.div_ceil(TILE), h.div_ceil(TILE));
    let mut sums = vec![[0f32; 4]; tw * th];
    for y in 0..h {
        for x in 0..w {
            if bits_around(raw, x, y) != 0 {
                continue;
            }
            let c = scene.xyz(y * w + x);
            if c[1] < REFERENCE_MIN_Y {
                continue;
            }
            let s = &mut sums[y / TILE * tw + x / TILE];
            for k in 0..3 {
                s[k] += c[k];
            }
            s[3] += 1.0;
        }
    }
    let refs = (0..tw * th)
        .map(|i| {
            let (tx, ty) = (i % tw, i / tw);
            let mut t = [0f32; 4];
            for ny in ty.saturating_sub(REACH)..=(ty + REACH).min(th - 1) {
                for nx in tx.saturating_sub(REACH)..=(tx + REACH).min(tw - 1) {
                    for k in 0..4 {
                        t[k] += sums[ny * tw + nx][k];
                    }
                }
            }
            (t[3] >= MIN_REFERENCE_PIXELS).then(|| ab([t[0], t[1], t[2]])).flatten()
        })
        .collect();
    (refs, tw)
}

/// Run every measurement on one file. The file is only read.
pub fn measure(path: &Path) -> Result<SpikeReport> {
    // Sensor orientation, so decoded pixels line up with the RAW mask.
    let base = DecodeOptions { flip: Some(0), ..DecodeOptions::full_quality() };
    let decode_raw = |strategy, simulated_saturation| {
        let params = RawHighlightParams { strategy, simulated_saturation };
        RawFile::open(path)?.decode_with_raw_highlights(&base, None, &params)
    };

    // The untouched decode doubles as the held-out truth and the source of references.
    let (truth, mut raw) = decode_raw(HighlightStrategy::Keep, 1.0)?;
    let truth = Scene::new(truth, raw.scene_scale);
    let (w, h) = (truth.decoded.width as usize, truth.decoded.height as usize);
    let (refs, tw) = references(&truth, &raw);

    let mut by_channels = [0u64; 4];
    let mut referenced = [0u64; 2];
    for y in 0..h {
        for x in 0..w {
            let n = (bits(&raw, x, y) & 7).count_ones() as usize;
            by_channels[n] += 1;
            if n > 0 && refs[y / TILE * tw + x / TILE].is_some() {
                referenced[usize::from(n == 3)] += 1;
            }
        }
    }

    // LibRaw's non-clipping modes store the image darker by the largest white-balance gain.
    let gain = raw.saturation.iter().copied().fold(1.0, f32::max);
    let mut neighbours = Vec::new();
    let mut decode_seconds = [0.0; 2];
    for (name, mode, scale) in [
        ("clip (default)", HighlightMode::Clip, 1.0),
        ("LibRaw unclip", HighlightMode::Unclip, gain),
        ("LibRaw blend", HighlightMode::Blend, gain),
        ("LibRaw reconstruct:5", HighlightMode::Reconstruct(5), gain),
        ("RAW reconstruct", HighlightMode::RawReconstruct, 0.0),
    ] {
        let mut file = RawFile::open(path)?;
        file.unpack()?;
        let started = std::time::Instant::now();
        let decoded = if mode == HighlightMode::RawReconstruct {
            let (decoded, found) =
                file.decode_with_raw_highlights(&base, None, &RawHighlightParams::default())?;
            (raw.replaced_sites, raw.limited_sites) = (found.replaced_sites, found.limited_sites);
            decoded
        } else {
            file.decode(&DecodeOptions { highlight: mode, ..base })?
        };
        let took = started.elapsed().as_secs_f64();
        let scale = match mode {
            HighlightMode::Clip => {
                decode_seconds[0] = took;
                scale
            }
            HighlightMode::RawReconstruct => {
                decode_seconds[1] = took;
                decoded.report.scene_scale
            }
            _ => scale,
        };
        let scene = Scene::new(decoded, scale);
        let (mut sum, mut n) = ([0f64; 2], [0u64; 2]);
        for y in 0..h {
            for x in 0..w {
                let channels = (bits(&raw, x, y) & 7).count_ones();
                let Some(reference) = refs[y / TILE * tw + x / TILE] else { continue };
                if channels == 0 {
                    continue;
                }
                if let Some(c) = ab(scene.xyz(y * w + x)) {
                    let k = usize::from(channels == 3);
                    sum[k] += distance(c, reference);
                    n[k] += 1;
                }
            }
        }
        neighbours.push(NeighbourRow {
            name,
            partial: sum[0] / n[0] as f64,
            full: sum[1] / n[1] as f64,
            at_ceiling: scene.at_ceiling(),
        });
    }

    let mut held_out = Vec::new();
    for level in HELD_OUT {
        for (name, strategy) in [
            ("clip (default)", HighlightStrategy::ClipAtWhite),
            ("keep", HighlightStrategy::Keep),
            ("RAW reconstruct", HighlightStrategy::Reconstruct),
        ] {
            let (decoded, sim) = decode_raw(strategy, level)?;
            let scene = Scene::new(decoded, sim.scene_scale);
            // colour, |stops|, signed stops, pixels; by saturated channel count.
            let mut sums = [[0f64; 4]; 3];
            for y in 0..h {
                for x in 0..w {
                    let channels = (bits(&sim, x, y) & 7).count_ones() as usize;
                    // Only where the sensor really did measure every channel.
                    if channels == 0 || bits_around(&sim, x, y) & 0b11_1000 != 0 {
                        continue;
                    }
                    let i = y * w + x;
                    let (a, b) = (scene.xyz(i), truth.xyz(i));
                    let (Some(ca), Some(cb)) = (ab(a), ab(b)) else { continue };
                    let stops = f64::from((a[1] / b[1]).log2());
                    let s = &mut sums[channels - 1];
                    s[0] += distance(ca, cb);
                    s[1] += stops.abs();
                    s[2] += stops;
                    s[3] += 1.0;
                }
            }
            for (i, s) in sums.iter().enumerate().filter(|(_, s)| s[3] > 0.0) {
                held_out.push(HeldOutRow {
                    level,
                    name,
                    channels: i + 1,
                    pixels: s[3] as u64,
                    colour: s[0] / s[3],
                    stops: s[1] / s[3],
                    bias: s[2] / s[3],
                });
            }
        }
    }

    Ok(SpikeReport {
        file: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        raw,
        pixels: (w * h) as u64,
        by_channels,
        referenced,
        neighbours,
        held_out,
        decode_seconds,
    })
}

impl fmt::Display for SpikeReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let r = &self.raw;
        writeln!(f, "== {} ({} pixels)", self.file, self.pixels)?;
        writeln!(
            f,
            "saturation level R/G/B vs default white: {:.2} / {:.2} / {:.2}",
            r.saturation[0], r.saturation[1], r.saturation[2]
        )?;
        writeln!(f, "saturated photosites R/G/B: {:?}", r.saturated_sites)?;
        writeln!(f, "valid photosites above default white R/G/B: {:?}", r.valid_sites_above_white)?;
        writeln!(f, "replaced photosites: {} ({} limited)", r.replaced_sites, r.limited_sites)?;
        writeln!(
            f,
            "pixels with 1/2/3 saturated channels: {} / {} / {}",
            self.by_channels[1], self.by_channels[2], self.by_channels[3]
        )?;
        writeln!(
            f,
            "decode seconds: clip {:.2}, RAW reconstruct {:.2}",
            self.decode_seconds[0], self.decode_seconds[1]
        )?;
        writeln!(
            f,
            "colour error vs unsaturated neighbours ({} partly, {} fully saturated pixels have one):",
            self.referenced[0], self.referenced[1]
        )?;
        for n in &self.neighbours {
            writeln!(
                f,
                "  {:<22} partly {:>7.2}  fully {:>7.2}  pixels at 16-bit ceiling {}",
                n.name, n.partial, n.full, n.at_ceiling
            )?;
        }
        writeln!(f, "held-out error vs measured values:")?;
        for h in &self.held_out {
            writeln!(
                f,
                "  sat x{:.1} {:<16} {}ch {:>9} px  colour {:>6.2}  luma {:.3} stops (bias {:+.3})",
                h.level, h.name, h.channels, h.pixels, h.colour, h.stops, h.bias
            )?;
        }
        Ok(())
    }
}
