//! Color palettes, pixel sampling and symbol classification.

use crate::layout::{Layout, TileMode};

/// 16 colors for the 16x16 / 4-bit mode: the 8 RGB-cube corners plus 8 points
/// on the RGB color wheel.  Minimum pairwise RGB distance is ~127.
pub const PALETTE16: [[u8; 3]; 16] = [
    [0, 0, 0],       // 0  black
    [255, 255, 255], // 1  white
    [255, 0, 0],     // 2  red
    [0, 255, 0],     // 3  green
    [0, 0, 255],     // 4  blue
    [255, 255, 0],   // 5  yellow
    [0, 255, 255],   // 6  cyan
    [255, 0, 255],   // 7  magenta
    [128, 0, 0],     // 8  dark red
    [255, 128, 0],   // 9  orange
    [128, 255, 0],   // 10 lime
    [0, 128, 0],     // 11 dark green
    [0, 255, 128],   // 12 spring green
    [0, 128, 255],   // 13 azure
    [128, 0, 255],   // 14 violet
    [255, 0, 128],   // 15 rose
];

/// 4 colors for the 8x8 / 2-bit mode: black, white, red, green.
/// Minimum pairwise RGB distance is 255.
pub const PALETTE4: [[u8; 3]; 4] = [
    [0, 0, 0],       // 0 black
    [255, 255, 255], // 1 white
    [255, 0, 0],     // 2 red
    [0, 255, 0],     // 3 green
];

/// Palette for the selected tile mode.
pub fn palette(mode: TileMode) -> &'static [[u8; 3]] {
    match mode {
        TileMode::Standard => &PALETTE16,
        TileMode::Dense => &PALETTE4,
    }
}

/// Float copy of a palette, used by the classifier and k-means fallback.
pub fn palette_f32(mode: TileMode) -> Vec<[f32; 3]> {
    palette(mode)
        .iter()
        .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
        .collect()
}

/// Average the central `2*sample_half` x `2*sample_half` pixels of every tile
/// in a raw RGB24 frame.  Returns one RGB triple per cell, in row-major order.
pub fn sample_cell_colors(frame: &[u8], width: usize, lay: &Layout) -> Vec<[f32; 3]> {
    let cell = lay.cell;
    let sample_half = lay.mode.sample_half();
    let lo = cell / 2 - sample_half;
    let hi = cell / 2 + sample_half;
    let box_side = hi - lo;
    let row_stride = width * 3;
    let mut out = Vec::with_capacity(lay.cells);

    for r in 0..lay.rows {
        for c in 0..lay.cols {
            let mut sum = [0u32; 3];
            for y in lo..hi {
                let row_start = (r * cell + y) * row_stride + (c * cell + lo) * 3;
                for x in 0..box_side {
                    let p = row_start + x * 3;
                    sum[0] += frame[p] as u32;
                    sum[1] += frame[p + 1] as u32;
                    sum[2] += frame[p + 2] as u32;
                }
            }
            let count = (box_side * box_side) as f32;
            out.push([
                sum[0] as f32 / count,
                sum[1] as f32 / count,
                sum[2] as f32 / count,
            ]);
        }
    }
    out
}

/// Index of the nearest center by squared RGB distance.  Ties keep the lowest
/// index, matching numpy's `argmin` in the Python version.
pub fn nearest(color: &[f32; 3], centers: &[[f32; 3]]) -> usize {
    let mut best = 0usize;
    let mut best_dist = f32::INFINITY;
    for (k, c) in centers.iter().enumerate() {
        let dr = color[0] - c[0];
        let dg = color[1] - c[1];
        let db = color[2] - c[2];
        let dist = dr * dr + dg * dg + db * db;
        if dist < best_dist {
            best_dist = dist;
            best = k;
        }
    }
    best
}

/// Classify every cell against the nominal palette.
pub fn classify_nominal(colors: &[[f32; 3]], palette: &[[f32; 3]]) -> Vec<u8> {
    colors.iter().map(|c| nearest(c, palette) as u8).collect()
}

/// Fallback: run k-means on this frame's tile colors, starting from the
/// palette, then map the converged centers back to palette indices.
///
/// Returns `None` if two centers collapse onto the same palette color, which
/// means the grouping is not trustworthy.
pub fn classify_adaptive(colors: &[[f32; 3]], palette: &[[f32; 3]]) -> Option<Vec<u8>> {
    let n = palette.len();
    let mut centers = palette.to_vec();
    let mut labels = vec![0u8; colors.len()];

    for _ in 0..10 {
        for (i, c) in colors.iter().enumerate() {
            labels[i] = nearest(c, &centers) as u8;
        }

        let mut sums = vec![[0f32; 3]; n];
        let mut counts = vec![0usize; n];
        for (i, &label) in labels.iter().enumerate() {
            let k = label as usize;
            counts[k] += 1;
            for ch in 0..3 {
                sums[k][ch] += colors[i][ch];
            }
        }

        let mut new_centers = centers.clone();
        for k in 0..n {
            if counts[k] > 0 {
                for ch in 0..3 {
                    new_centers[k][ch] = sums[k][ch] / counts[k] as f32;
                }
            }
        }

        // numpy.allclose(new, centers, atol=0.02) with its default rtol=1e-5.
        let converged = (0..n).all(|k| {
            (0..3).all(|ch| {
                let diff = (new_centers[k][ch] - centers[k][ch]).abs();
                diff <= 0.02 + 1e-5 * centers[k][ch].abs()
            })
        });
        centers = new_centers;
        if converged {
            break;
        }
    }

    let mut mapping = vec![0u8; n];
    let mut seen = 0u32;
    for k in 0..n {
        let m = nearest(&centers[k], palette);
        mapping[k] = m as u8;
        seen |= 1u32 << m;
    }
    if (seen.count_ones() as usize) < n {
        return None;
    }
    Some(labels.iter().map(|&l| mapping[l as usize]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nominal_classification_is_identity() {
        for mode in [TileMode::Standard, TileMode::Dense] {
            let palette = palette_f32(mode);
            assert_eq!(
                classify_nominal(&palette, &palette),
                (0..palette.len() as u8).collect::<Vec<u8>>()
            );
        }
    }

    #[test]
    fn adaptive_classification_recovers_shifted_colors() {
        for mode in [TileMode::Standard, TileMode::Dense] {
            // Simulate a global color shift (e.g. a range/color-matrix mismatch).
            let palette = palette_f32(mode);
            let shifted: Vec<[f32; 3]> = palette
                .iter()
                .map(|c| [c[0] * 0.85 + 5.0, c[1] * 0.85 + 5.0, c[2] * 0.85 + 5.0])
                .collect();
            assert_eq!(
                classify_adaptive(&shifted, &palette).unwrap(),
                (0..palette.len() as u8).collect::<Vec<u8>>()
            );
        }
    }
}
