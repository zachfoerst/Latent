//! RAW-domain highlight reconstruction (experimental spike).
//!
//! Runs on the Bayer mosaic after black subtraction and white balance, before demosaicing,
//! so a rebuilt sample feeds the demosaic like any measured one. Enabled only by
//! [`HighlightMode::RawReconstruct`](crate::HighlightMode::RawReconstruct).
//!
//! ## Method
//!
//! 1. Average the log ratios R/G and B/G of bright, unsaturated Bayer quads over 8x8-quad
//!    tiles, then fill the tiles that have none from coarser averages of their surroundings.
//!    That gives every location a local estimate of the scene's colour.
//!    A second estimate adds quads with one saturated channel, once repaired as below; it is
//!    used where two or three channels are lost.
//! 2. In a quad with a saturated channel, each channel that still holds data predicts the
//!    scene level as `value / local ratio`; their geometric mean gives the level, and
//!    `level * local ratio` replaces the saturated channel. A replacement is never lower than
//!    the saturated reading, because saturation is a lower bound on the real light.
//! 3. As the last usable channel also saturates, the local colour fades to neutral, so
//!    areas with no information become white rather than an invented hue.
//!
//! Replacement fades in over the last few percent below saturation to avoid a visible edge.
//! This is Latent's own formulation; no code or constants come from another RAW engine.

/// Extra range stored above the largest white-balance gain. The decoder's buffers are 16-bit,
/// so samples are divided by this to leave rebuilt values somewhere to go.
const HEADROOM: f32 = 2.0;
/// Quads per colour-estimate tile, per axis.
const TILE: usize = 8;
/// Replacement fades in between these fractions of saturation.
const FADE: (f32, f32) = (0.96, 0.995);
/// The local colour fades to neutral as the least exposed channel crosses this range.
const NEUTRAL_FADE: (f32, f32) = (0.85, 1.0);
/// Quads whose brightest channel is below this fraction of saturation are too dark (or too
/// unrelated to the highlight) to inform its colour.
const MIN_COLOUR_LEVEL: f32 = 0.1;

/// What to do with samples at sensor saturation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HighlightStrategy {
    /// Estimate saturated channels from the ones that still hold data.
    #[default]
    Reconstruct,
    /// Keep every sample as measured. Saturated areas take on a cast (usually magenta).
    Keep,
    /// Cut every channel at the lowest channel's saturation, as the default decode does.
    ClipAtWhite,
}

/// Parameters for one run of the stage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawHighlightParams {
    /// How saturated samples are treated.
    pub strategy: HighlightStrategy,
    /// Pretend the sensor saturated at this fraction of its real level. Below 1.0 this turns
    /// measured highlights into a test with known answers; 1.0 for real use.
    pub simulated_saturation: f32,
}

impl Default for RawHighlightParams {
    fn default() -> Self {
        RawHighlightParams { strategy: HighlightStrategy::default(), simulated_saturation: 1.0 }
    }
}

/// What the stage found.
#[derive(Clone, Debug)]
pub struct RawHighlightReport {
    /// Bayer quads per row.
    pub quads_wide: usize,
    /// Bayer quad rows.
    pub quads_high: usize,
    /// Per quad: bits 0..=2 are R, G, B saturated at the effective (possibly simulated)
    /// level; bits 3..=5 are the same at the real sensor level.
    pub mask: Vec<u8>,
    /// Saturation level of R, G, B relative to the level the default decode clips at.
    pub saturation: [f32; 3],
    /// Multiplier that returns decoded samples to the default decode's scale.
    pub scene_scale: f32,
    /// Photosites at sensor saturation (R, G, B).
    pub saturated_sites: [u64; 3],
    /// Photosites holding valid data above the level the default decode clips at (R, G, B).
    pub valid_sites_above_white: [u64; 3],
    /// Photosites replaced by an estimate.
    pub replaced_sites: u64,
    /// Estimates that exceeded the available headroom and were limited to it.
    pub limited_sites: u64,
}

/// The decoder's working mosaic. See `latent_raw_mosaic_hook` in the shim for the layout.
pub(crate) struct Mosaic<'a> {
    pub data: &'a mut [[u16; 4]],
    pub width: usize,
    pub height: usize,
    pub filters: u32,
    pub shrunk: bool,
    pub saturation: [f32; 4],
}

/// RGB channel of a LibRaw CFA index (G2 is 3).
const RGB: [usize; 4] = [0, 1, 2, 1];

fn cfa(filters: u32, row: usize, col: usize) -> usize {
    ((filters >> ((((row << 1) & 14) | (col & 1)) << 1)) & 3) as usize
}

fn smoothstep(range: (f32, f32), x: f32) -> f32 {
    let t = ((x - range.0) / (range.1 - range.0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The four photosites of one quad as (offset into the row pair, CFA index).
type QuadSites = [(usize, usize); 4];

/// Weighted sums of ln(R/G) and ln(B/G).
#[derive(Clone, Copy, Default)]
struct Acc {
    rg: f32,
    bg: f32,
    w: f32,
}

/// Per-thread counters.
#[derive(Default)]
struct Counts {
    saturated: [u64; 3],
    above_white: [u64; 3],
    replaced: u64,
    limited: u64,
}

/// Run the stage in place. Returns `None` for layouts it does not handle (non-Bayer CFAs,
/// four-colour sensors, or an image with no complete quad).
pub(crate) fn process(m: Mosaic<'_>, params: &RawHighlightParams) -> Option<RawHighlightReport> {
    let channels: Vec<usize> = (0..4).map(|i| cfa(m.filters, i / 2, i % 2)).collect();
    let mut sorted = channels.clone();
    sorted.sort_unstable();
    // Bayer has one R, one B and two greens, numbered 1 and 3 or both 1.
    let bayer = m.filters >= 1000 && (sorted == [0, 1, 2, 3] || sorted == [0, 1, 1, 2]);
    let step = if m.shrunk { 1 } else { 2 };
    let (qw, qh) = (m.width / step, m.height / step);
    let sat = m.saturation;
    if !bayer || qw == 0 || qh == 0 || sat.iter().any(|&s| s.is_nan() || s <= 0.0) {
        return None;
    }

    let white = sat[0].min(sat[1]).min(sat[2]);
    let top = sat[0].max(sat[1]).max(sat[2]);
    let sim = params.simulated_saturation.clamp(0.01, 1.0);
    let eff: [f32; 4] = std::array::from_fn(|c| sat[c] * sim);

    let sites = |q: usize| -> QuadSites {
        if m.shrunk {
            std::array::from_fn(|c| (q, c))
        } else {
            std::array::from_fn(|i| ((i / 2) * m.width + q * 2 + i % 2, channels[i]))
        }
    };

    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let rows_per_job = qh.div_ceil(threads).next_multiple_of(TILE);
    let samples_per_job = rows_per_job * step * m.width;

    // Pass 1: saturation mask, counts, and local colour from unsaturated quads.
    let (tw, th) = (qw.div_ceil(TILE), qh.div_ceil(TILE));
    let mut tiles = vec![Acc::default(); tw * th];
    let mut mask = vec![0u8; qw * qh];
    let mut counts = Counts::default();
    std::thread::scope(|s| {
        let jobs: Vec<_> = m
            .data
            .chunks(samples_per_job)
            .zip(mask.chunks_mut(rows_per_job * qw))
            .zip(tiles.chunks_mut(rows_per_job / TILE * tw))
            .map(|((data, mask), tiles)| {
                let sites = &sites;
                s.spawn(move || {
                    let mut n = Counts::default();
                    for (y, row_mask) in mask.chunks_mut(qw).enumerate() {
                        let row = &data[y * step * m.width..];
                        for (x, bits) in row_mask.iter_mut().enumerate() {
                            let mut v = [0f32; 3];
                            let mut level = [0f32; 3];
                            for (at, c) in sites(x) {
                                let (raw, k) = (row[at][c] as f32, RGB[c]);
                                if raw >= FADE.1 * sat[c] {
                                    *bits |= 8 << k;
                                    n.saturated[k] += 1;
                                } else if raw > white {
                                    n.above_white[k] += 1;
                                }
                                let val = raw.min(eff[c]);
                                level[k] = level[k].max(val / eff[c]);
                                v[k] += if k == 1 { 0.5 * val } else { val };
                            }
                            for k in 0..3 {
                                if level[k] >= FADE.1 {
                                    *bits |= 1 << k;
                                }
                            }
                            let peak = level[0].max(level[1]).max(level[2]);
                            if peak < FADE.0 && peak > MIN_COLOUR_LEVEL && v.iter().all(|&v| v > 0.0) {
                                let t = &mut tiles[y / TILE * tw + x / TILE];
                                let w = peak * peak;
                                t.rg += w * (v[0] / v[1]).ln();
                                t.bg += w * (v[2] / v[1]).ln();
                                t.w += w;
                            }
                        }
                    }
                    n
                })
            })
            .collect();
        for job in jobs {
            let n = job.join().expect("highlight analysis thread");
            for k in 0..3 {
                counts.saturated[k] += n.saturated[k];
                counts.above_white[k] += n.above_white[k];
            }
        }
    });
    // Quads missing one channel are repaired reliably from the other two, and sit closer to
    // the fully lost core than any unsaturated quad does. Let them inform its colour.
    let rim = fill_colour(tiles.clone(), tw, th);
    if params.strategy == HighlightStrategy::Reconstruct {
        std::thread::scope(|s| {
            for (job, ((data, mask), tiles)) in m
                .data
                .chunks(samples_per_job)
                .zip(mask.chunks(rows_per_job * qw))
                .zip(tiles.chunks_mut(rows_per_job / TILE * tw))
                .enumerate()
            {
                let (sites, rim) = (&sites, &rim);
                s.spawn(move || {
                    for (i, bits) in mask.iter().enumerate().filter(|(_, b)| (*b & 7).count_ones() == 1) {
                        let (x, y) = (i % qw, i / qw);
                        let row = &data[y * step * m.width..];
                        let mut v = [0f32; 3];
                        for (at, c) in sites(x) {
                            v[RGB[c]] += (row[at][c] as f32).min(eff[c]) * if RGB[c] == 1 { 0.5 } else { 1.0 };
                        }
                        let lost = (bits & 7).trailing_zeros() as usize;
                        let ratio = rim.sample(x, job * rows_per_job + y);
                        let mut ln = v.map(|v| v.max(1.0).ln());
                        let known: f32 = (0..3).filter(|&k| k != lost).map(|k| ln[k] - ratio[k]).sum();
                        ln[lost] = ln[lost].max(0.5 * known + ratio[lost]);
                        let t = &mut tiles[y / TILE * tw + x / TILE];
                        t.rg += ln[0] - ln[1];
                        t.bg += ln[2] - ln[1];
                        t.w += 1.0;
                    }
                });
            }
        });
    }
    let core = fill_colour(tiles, tw, th);

    // Pass 2: replace, then store with headroom.
    let limit = top * HEADROOM;
    std::thread::scope(|s| {
        let jobs: Vec<_> = m
            .data
            .chunks_mut(samples_per_job)
            .enumerate()
            .map(|(job, data)| {
                let (sites, rim, core, mask) = (&sites, &rim, &core, &mask);
                s.spawn(move || {
                    let mut n = Counts::default();
                    let first = job * rows_per_job;
                    let rows = (data.len() / (step * m.width)).min(qh.saturating_sub(first));
                    if params.strategy == HighlightStrategy::Reconstruct {
                        for y in 0..rows {
                            let row = &mut data[y * step * m.width..];
                            for x in 0..qw {
                                rebuild_quad(row, &sites(x), &eff, limit, &mut n, || {
                                    let lost = (mask[(first + y) * qw + x] & 7).count_ones();
                                    if lost > 1 { core } else { rim }.sample(x, first + y)
                                });
                            }
                        }
                    }
                    // Everything the quad loop did not store: all samples for the other
                    // strategies, or just an odd last row or column.
                    let clip = params.strategy == HighlightStrategy::ClipAtWhite;
                    let done = |i: usize| {
                        params.strategy == HighlightStrategy::Reconstruct
                            && i / m.width < rows * step
                            && i % m.width < qw * step
                    };
                    for (_, px) in data.iter_mut().enumerate().filter(|(i, _)| !done(*i)) {
                        for (c, v) in px.iter_mut().enumerate() {
                            let ceiling = if clip { white * sim } else { eff[c] };
                            *v = ((*v as f32).min(ceiling) / HEADROOM).round() as u16;
                        }
                    }
                    n
                })
            })
            .collect();
        for job in jobs {
            let n = job.join().expect("highlight rebuild thread");
            counts.replaced += n.replaced;
            counts.limited += n.limited;
        }
    });

    Some(RawHighlightReport {
        quads_wide: qw,
        quads_high: qh,
        mask,
        saturation: std::array::from_fn(|k| sat[k] / white),
        scene_scale: HEADROOM * 65535.0 / white,
        saturated_sites: counts.saturated,
        valid_sites_above_white: counts.above_white,
        replaced_sites: counts.replaced,
        limited_sites: counts.limited,
    })
}

/// Rebuild one quad and store it divided by [`HEADROOM`]. `colour` is only evaluated when
/// something is saturated.
#[inline]
fn rebuild_quad(
    row: &mut [[u16; 4]],
    sites: &QuadSites,
    eff: &[f32; 4],
    limit: f32,
    n: &mut Counts,
    colour: impl FnOnce() -> [f32; 3],
) {
    let vals: [f32; 4] = std::array::from_fn(|i| {
        let (at, c) = sites[i];
        (row[at][c] as f32).min(eff[c])
    });
    let mut v = [0f32; 3];
    let mut level = [0f32; 3];
    for (i, &(_, c)) in sites.iter().enumerate() {
        let k = RGB[c];
        v[k] += if k == 1 { 0.5 * vals[i] } else { vals[i] };
        level[k] = level[k].max(vals[i] / eff[c]);
    }
    let mut out = vals;
    if level.iter().any(|&l| l > FADE.0) {
        let least = level[0].min(level[1]).min(level[2]);
        let keep = 1.0 - smoothstep(NEUTRAL_FADE, least);
        let ln_ratio = colour().map(|c| c * keep);
        // With nothing measured, the light is at least what the hardest channel to
        // saturate implies.
        let floor = (0..3).map(|k| eff[k].ln() - ln_ratio[k]).fold(f32::MIN, f32::max);
        let (mut sum, mut weight) = (0.02 * floor, 0.02);
        for k in 0..3 {
            let w = 1.0 - smoothstep(FADE, level[k]);
            if v[k] > 0.0 {
                sum += w * (v[k].ln() - ln_ratio[k]);
                weight += w;
            }
        }
        let ln_level = sum / weight;
        for (i, &(_, c)) in sites.iter().enumerate() {
            let t = smoothstep(FADE, vals[i] / eff[c]);
            if t > 0.0 {
                let estimate = (ln_level + ln_ratio[RGB[c]]).exp();
                n.replaced += 1;
                if estimate > limit {
                    n.limited += 1;
                }
                out[i] += t * (estimate.min(limit) - vals[i]).max(0.0);
            }
        }
    }
    for (i, &(at, c)) in sites.iter().enumerate() {
        row[at][c] = (out[i] / HEADROOM).round().min(65535.0) as u16;
    }
}

/// Local colour as ln(R/G), ln(B/G) per tile, complete over the whole frame.
struct Colour {
    data: Vec<[f32; 2]>,
    w: usize,
    h: usize,
}

impl Colour {
    /// Bilinear lookup in tile units, where tile centres sit at half-integers.
    fn at(&self, x: f32, y: f32) -> [f32; 2] {
        let split = |p: f32, n: usize| {
            let p = (p - 0.5).clamp(0.0, (n - 1) as f32);
            let i = p as usize;
            (i, (i + 1).min(n - 1), p - i as f32)
        };
        let (x0, x1, fx) = split(x, self.w);
        let (y0, y1, fy) = split(y, self.h);
        std::array::from_fn(|k| {
            let g = |x: usize, y: usize| self.data[y * self.w + x][k];
            let a = g(x0, y0) * (1.0 - fx) + g(x1, y0) * fx;
            let b = g(x0, y1) * (1.0 - fx) + g(x1, y1) * fx;
            a * (1.0 - fy) + b * fy
        })
    }

    /// Log ratios of R, G, B to G at a quad.
    fn sample(&self, qx: usize, qy: usize) -> [f32; 3] {
        let t = TILE as f32;
        let [r, b] = self.at((qx as f32 + 0.5) / t, (qy as f32 + 0.5) / t);
        [r, 0.0, b]
    }
}

/// Fill tiles that have little or no evidence from progressively coarser averages, starting
/// from neutral for a frame with none at all.
fn fill_colour(tiles: Vec<Acc>, w: usize, h: usize) -> Colour {
    /// Evidence (in fully bright quads) at which a tile's own colour outweighs its parent's.
    const PRIOR: f32 = 0.5;
    let mut levels = vec![(tiles, w, h)];
    while let Some((fine, w, h)) = levels.last().filter(|(_, w, h)| w * h > 1) {
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut coarse = vec![Acc::default(); cw * ch];
        for (i, t) in fine.iter().enumerate() {
            let c = &mut coarse[(i / w / 2) * cw + i % w / 2];
            c.rg += t.rg;
            c.bg += t.bg;
            c.w += t.w;
        }
        levels.push((coarse, cw, ch));
    }
    let mut parent = Colour { data: vec![[0.0; 2]], w: 1, h: 1 };
    for (acc, w, h) in levels.into_iter().rev() {
        let data = acc
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let up = parent.at(((i % w) as f32 + 0.5) / 2.0, ((i / w) as f32 + 0.5) / 2.0);
                let total = t.w + PRIOR;
                [(t.rg + PRIOR * up[0]) / total, (t.bg + PRIOR * up[1]) / total]
            })
            .collect();
        parent = Colour { data, w, h };
    }
    parent
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RGGB with the second green numbered 3, as LibRaw reports it.
    const RGGB: u32 = 0xb4b4_b4b4;
    /// White balance like a daylight Panasonic file: green saturates first.
    const SAT: [f32; 4] = [65535.0, 30000.0, 55000.0, 30000.0];

    /// A horizontal ramp of constant colour, saturated where the sensor would saturate.
    /// Returns the mosaic and the unsaturated truth.
    fn ramp(w: usize, h: usize, colour: [f32; 3], peak: f32) -> (Vec<[u16; 4]>, Vec<f32>) {
        let mut data = vec![[0u16; 4]; w * h];
        let mut truth = vec![0f32; w * h];
        for (i, px) in data.iter_mut().enumerate() {
            let c = cfa(RGGB, i / w, i % w);
            let level = peak * ((i % w) / 2 + 1) as f32 / (w / 2) as f32;
            truth[i] = level * colour[RGB[c]];
            px[c] = truth[i].min(SAT[c]).round() as u16;
        }
        (data, truth)
    }

    fn run(data: &mut [[u16; 4]], w: usize, strategy: HighlightStrategy) -> RawHighlightReport {
        let height = data.len() / w;
        process(
            Mosaic { data, width: w, height, filters: RGGB, shrunk: false, saturation: SAT },
            &RawHighlightParams { strategy, ..Default::default() },
        )
        .expect("Bayer input")
    }

    #[test]
    fn a_saturated_green_is_recovered_from_red_and_blue() {
        // Green runs 50% past saturation while red and blue stay below theirs.
        let (w, h) = (256, 64);
        let (mut data, truth) = ramp(w, h, [0.7, 1.0, 1.1], 45000.0);
        let report = run(&mut data, w, HighlightStrategy::Reconstruct);
        assert!(report.saturated_sites[1] > 0);
        assert_eq!((report.saturated_sites[0], report.saturated_sites[2]), (0, 0));
        assert_eq!(report.limited_sites, 0);
        for (i, px) in data.iter().enumerate() {
            let got = px[cfa(RGGB, i / w, i % w)] as f32 * HEADROOM;
            assert!(
                (got - truth[i]).abs() <= 0.02 * truth[i] + 2.0,
                "site {i}: rebuilt {got}, truth {}",
                truth[i]
            );
        }
    }

    #[test]
    fn a_fully_saturated_area_becomes_neutral() {
        let w = 128;
        let mut data = vec![[0u16; 4]; w * 64];
        for (i, px) in data.iter_mut().enumerate() {
            let c = cfa(RGGB, i / w, i % w);
            px[c] = SAT[c] as u16;
        }
        run(&mut data, w, HighlightStrategy::Reconstruct);
        for (i, px) in data.iter().enumerate() {
            let got = px[cfa(RGGB, i / w, i % w)] as f32 * HEADROOM;
            assert!((got - 65535.0).abs() < 70.0, "site {i} is {got}, expected neutral white");
        }
    }

    #[test]
    fn unsaturated_data_is_only_rescaled() {
        let w = 128;
        let (original, _) = ramp(w, 64, [0.7, 1.0, 1.1], 25000.0);
        let mut data = original.clone();
        let report = run(&mut data, w, HighlightStrategy::Reconstruct);
        assert_eq!(report.replaced_sites, 0);
        for (a, b) in original.iter().flatten().zip(data.iter().flatten()) {
            assert_eq!((*a as f32 / HEADROOM).round() as u16, *b);
        }
    }

    #[test]
    fn non_bayer_layouts_are_refused() {
        let mut data = vec![[0u16; 4]; 64];
        let m = Mosaic { data: &mut data, width: 8, height: 8, filters: 9, shrunk: false, saturation: SAT };
        assert!(process(m, &RawHighlightParams::default()).is_none());
    }
}
