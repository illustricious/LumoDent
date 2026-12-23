//! What NanoPix does to a fresh frame: the Image Preference chain of
//! FUN_004f3ee0 (NanoPix.exe) with the CLAHE and adaptive contrast of
//! IOSensorAcquisition.dll, on 16-bit samples.
//!
//! The frame is expected in radiograph polarity (air dark, enamel bright).
//! The reference's polarity at this step was not established.

use std::cmp::{max, min};

/// Image Preference, in the order of the reference's list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Preference {
    #[default]
    Endodontic,
    Periodontic,
    Restorative,
}

/// Smart Contrast runs 1..=5 and starts at 3.
pub const DEFAULT_LEVEL: u8 = 3;

/// The chain for one frame. `e_series` picks NanoPix-E's chain; NanoPix 1,
/// 1.5 and 2 have their own.
pub fn apply(px: &mut [u16], width: usize, height: usize, preference: Preference, level: u8, e_series: bool) {
    if width < 16 || height < 16 || px.len() != width * height {
        return;
    }
    let level = level.clamp(1, 5) as u32;
    let image = Frame { width, height };
    stretch(px);
    if e_series {
        match preference {
            Preference::Endodontic => {
                image.median(px);
                window_levels(px, 14660);
                image.clahe(px, (4, 3), 249);
                image.contrast(px, level as f64 * 0.5 + 1.0, 1.64);
                gamma(px, 0.8);
            }
            Preference::Periodontic => {
                window_levels(px, 10000);
                image.clahe(px, (3, 2), (level + 1) * 256);
            }
            Preference::Restorative => {
                window_levels(px, 10000);
                image.contrast(px, (level + 1) as f64, 1.5);
                gamma(px, 0.8);
                image.median(px);
            }
        }
        return;
    }
    window_levels(px, 10000);
    match preference {
        Preference::Periodontic => image.clahe(px, (3, 2), (level + 1) * 256),
        other => {
            if other == Preference::Endodontic {
                image.clahe(px, (3, 2), 754);
            }
            image.contrast(px, (level + 1) as f64, 1.5);
            gamma(px, 0.8);
            image.median(px);
        }
    }
}

/// ImageNormalizeEx to the full 16-bit range.
fn stretch(px: &mut [u16]) {
    let (lo, hi) = bounds(px);
    if hi == lo {
        return;
    }
    let scale = 65535.0 / (hi - lo) as f64;
    px.iter_mut().for_each(|v| *v = ((*v - lo) as f64 * scale) as u16);
}

fn bounds(px: &[u16]) -> (u16, u16) {
    px.iter().fold((u16::MAX, 0), |(lo, hi), &v| (min(lo, v), max(hi, v)))
}

/// MultScaleWLN with n = 10 and output 0..65535: the mean of ten linear
/// windows from `min + k(a − min)/10` to the image's maximum.
fn window_levels(px: &mut [u16], a: u16) {
    let (lo, hi) = bounds(px);
    let (lo, hi) = (lo as f64, hi as f64);
    let windows: Vec<(f64, f64)> = (1..=10).map(|k| (lo + k as f64 * (a as f64 - lo) / 10.0, hi + k as f64 * (65535.0 - hi) / 10.0)).collect();
    let curve: Vec<u16> = (0..=u16::MAX)
        .map(|i| {
            let i = i as f64;
            let sum: f64 = windows
                .iter()
                .map(|&(x1, x2)| {
                    if (x1 - x2).abs() < 1e-6 {
                        32767.5
                    } else {
                        ((i - x1) * 65535.0 / (x2 - x1)).clamp(0.0, 65535.0)
                    }
                })
                .sum();
            (sum / 10.0) as u16
        })
        .collect();
    px.iter_mut().for_each(|v| *v = curve[*v as usize]);
}

/// GammaCorrect on 16-bit data: the curve runs between the image's own
/// minimum and maximum.
fn gamma(px: &mut [u16], exponent: f64) {
    let (lo, hi) = bounds(px);
    if hi == lo {
        return;
    }
    let (lo, span) = (lo as f64, (hi - lo) as f64);
    let curve: Vec<u16> = (0..=u16::MAX).map(|v| (((v as f64 - lo).max(0.0) / span).powf(exponent) * span + lo).min(hi as f64) as u16).collect();
    px.iter_mut().for_each(|v| *v = curve[*v as usize]);
}

#[derive(Clone, Copy)]
struct Frame {
    width: usize,
    height: usize,
}

fn mirror(i: isize, n: usize) -> usize {
    let last = n as isize - 1;
    let i = i.abs();
    (if i > last { 2 * last - i } else { i }).clamp(0, last) as usize
}

impl Frame {
    /// MedianSmooth with radius 2.
    fn median(self, px: &mut [u16]) {
        let (w, h) = (self.width, self.height);
        let source = px.to_vec();
        let mut window = [0u16; 25];
        for y in 0..h {
            let rows: [usize; 5] = std::array::from_fn(|i| mirror(y as isize + i as isize - 2, h) * w);
            for x in 0..w {
                let columns: [usize; 5] = std::array::from_fn(|i| mirror(x as isize + i as isize - 2, w));
                for (j, row) in rows.iter().enumerate() {
                    for (i, column) in columns.iter().enumerate() {
                        window[j * 5 + i] = source[row + column];
                    }
                }
                px[y * w + x] = *window.select_nth_unstable(12).1;
            }
        }
    }

    /// Mean of the 21×21 window around each pixel.
    fn local_mean(self, values: &[f64]) -> Vec<f64> {
        const R: isize = 10;
        const N: f64 = (2 * R + 1) as f64;
        let (w, h) = (self.width, self.height);
        let mut across = vec![0.0; values.len()];
        for y in 0..h {
            let row = &values[y * w..(y + 1) * w];
            let mut sum: f64 = (-R..=R).map(|d| row[mirror(d, w)]).sum();
            for x in 0..w {
                across[y * w + x] = sum / N;
                sum += row[mirror(x as isize + R + 1, w)] - row[mirror(x as isize - R, w)];
            }
        }
        let mut out = vec![0.0; values.len()];
        for x in 0..w {
            let at = |y: isize| across[mirror(y, h) * w + x];
            let mut sum: f64 = (-R..=R).map(at).sum();
            for y in 0..h {
                out[y * w + x] = sum / N;
                sum += at(y as isize + R + 1) - at(y as isize - R);
            }
        }
        out
    }

    /// AdaptiveContrastEnhancementQuick, window radius 10: the detail around
    /// the local mean is scaled by `gain · min(σ image / σ local, limit)`.
    fn contrast(self, px: &mut [u16], gain: f64, limit: f64) {
        let values: Vec<f64> = px.iter().map(|&v| v as f64).collect();
        let count = values.len() as f64;
        let average = values.iter().sum::<f64>() / count;
        let spread = (values.iter().map(|v| (v - average).powi(2)).sum::<f64>() / count).sqrt();
        let mean = self.local_mean(&values);
        let squares = self.local_mean(&values.iter().map(|v| v * v).collect::<Vec<_>>());
        for (i, v) in px.iter_mut().enumerate() {
            let variance = squares[i] - mean[i] * mean[i];
            // Below this the variance is rounding noise of a flat area.
            let out = if variance <= 1e-3 { mean[i] } else { (values[i] - mean[i]) * gain * (spread / variance.sqrt()).min(limit) + mean[i] };
            *v = out.clamp(0.0, 65535.0) as u16;
        }
    }

    /// clahe_16U with 256 bins: a clipped histogram per tile, then bilinear
    /// interpolation between the tiles' mappings.
    fn clahe(self, px: &mut [u16], (tx, ty): (usize, usize), limit: u32) {
        const BINS: usize = 256;
        let (w, h) = (self.width, self.height);
        let (tw, th) = (w / tx, h / ty);
        let bin = |v: u16| ((v as f32 * ((BINS - 1) as f32 / 65535.0)) as usize).min(BINS - 1);
        let mut maps = vec![[0f32; BINS]; tx * ty];
        for j in 0..ty {
            for i in 0..tx {
                let mut hist = [0f32; BINS];
                for y in j * th..(j + 1) * th {
                    for x in i * tw..(i + 1) * tw {
                        hist[bin(px[y * w + x])] += 1.0;
                    }
                }
                let mut excess = 0i32;
                for n in hist.iter_mut() {
                    if *n > limit as f32 {
                        excess = (excess as f32 + (*n - limit as f32)) as i32;
                        *n = limit as f32;
                    }
                }
                // The clipped counts go back to the bins above the lowest one in use.
                let start = hist.iter().position(|&n| n > 0.0).map_or(BINS, |p| p + 1);
                if start >= BINS {
                    continue; // A flat tile: the reference reads past its table here.
                }
                let share = excess as f32 / max(1, BINS - start) as f32;
                hist[start..].iter_mut().for_each(|n| *n += share);
                let scale = 1.0 / ((tw * th) as f32 - hist[start]);
                let map = &mut maps[j * tx + i];
                for b in start..BINS {
                    map[b] = hist[b] * scale + map[b - 1];
                }
            }
        }
        // For one axis: the two tiles around a position and the second's weight.
        let around = |p: usize, size: usize, count: usize| {
            if p <= size / 2 {
                (0, 0, 0.0)
            } else if p >= (count - 1) * size + size / 2 {
                (count - 1, count - 1, 0.0)
            } else {
                let k = (p - size / 2) / size;
                (k, k + 1, (p - (k * size + size / 2)) as f32 / size as f32)
            }
        };
        for y in 0..h {
            let (j0, j1, fy) = around(y, th, ty);
            for x in 0..w {
                let (i0, i1, fx) = around(x, tw, tx);
                let b = bin(px[y * w + x]);
                let at = |i: usize, j: usize| maps[j * tx + i][b];
                let top = at(i0, j0) * (1.0 - fx) + at(i1, j0) * fx;
                let bottom = at(i0, j1) * (1.0 - fx) + at(i1, j1) * fx;
                let v = (top * (1.0 - fy) + bottom * fy) * 65535.0;
                px[y * w + x] = ((v + 0.5).clamp(0.0, 65535.0) + 0.5) as u16;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(w: usize, h: usize) -> Vec<u16> {
        (0..w * h).map(|i| (1000 + (i % w) * 20 + (i / w) * 10 + (i % 7) * 30) as u16).collect()
    }

    #[test]
    fn every_chain_keeps_dark_and_bright_apart() {
        let (w, h) = (96, 72);
        for preference in [Preference::Endodontic, Preference::Periodontic, Preference::Restorative] {
            for e_series in [true, false] {
                let mut px = ramp(w, h);
                apply(&mut px, w, h, preference, 3, e_series);
                let column = |x: usize| (10..h - 10).map(|y| px[y * w + x] as u64).sum::<u64>();
                assert!(column(10) < column(w - 10), "{preference:?} {e_series}");
            }
        }
    }

    #[test]
    fn flat_and_tiny_frames_survive() {
        let mut flat = vec![500u16; 64 * 64];
        apply(&mut flat, 64, 64, Preference::Endodontic, 3, true);
        assert!(flat.iter().all(|&v| v == flat[0]));
        let mut tiny = vec![1u16, 2, 3, 4];
        apply(&mut tiny, 2, 2, Preference::Restorative, 9, false);
        assert_eq!(tiny, [1, 2, 3, 4]);
    }

    #[test]
    fn helpers() {
        let mut px = vec![100u16, 300, 500];
        stretch(&mut px);
        assert_eq!(px, [0, 32767, 65535]);
        gamma(&mut px, 1.0);
        assert_eq!(px, [0, 32767, 65535]);
        // A spike disappears in the median.
        let frame = Frame { width: 8, height: 8 };
        let mut img = vec![10u16; 64];
        img[27] = 9000;
        frame.median(&mut img);
        assert_eq!(img, vec![10u16; 64]);
    }
}
