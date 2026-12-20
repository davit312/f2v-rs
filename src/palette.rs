//! 16-color palette, tile geometry, pixel sampling and symbol classification.

use crate::layout::Layout;

/// Tile size in pixels.
///
/// 16 aligns with H.264 macroblocks and their 16x16 transform blocks.  At
/// 1920x1080 the grid is 120 x 67 tiles with an 8 px strip left black at the
/// bottom; at 1280x720 it is 80 x 45 with no margin at all.
pub const CELL: usize = 16;

/// Half the side of the square box we average at the centre of each tile.
/// With CELL = 16 this samples the central 8x8 pixels, staying clear of the
/// tile borders where lossy compression rings and bleeds between colors.
pub const SAMPLE_HALF: usize = 4;

/// 16 colors: the 8 RGB-cube corners plus 8 points between them on the RGB
/// color wheel.  Minimum pairwise RGB distance is ~127, so lossy compression
/// and 4:2:0 chroma subsampling leave the tile centers easy to classify.
///
/// The index into this table is the base-16 symbol stored by the tile.
pub const PALETTE: [[u8; 3]; 16] = [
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

/// Float copy of the palette, used by the classifier and k-means fallback.
pub fn palette_f32() -> [[f32; 3]; 16] {
    PALETTE.map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
}

/// Average the central `2*SAMPLE_HALF` x `2*SAMPLE_HALF` pixels of every tile
/// in a raw RGB24 frame.  Returns one RGB triple per cell, in row-major order.
pub fn sample_cell_colors(frame: &[u8], width: usize, lay: &Layout) -> Vec<[f32; 3]> {
    let cell = lay.cell;
    let lo = cell / 2 - SAMPLE_HALF;
    let hi = cell / 2 + SAMPLE_HALF;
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
pub fn nearest(color: &[f32; 3], centers: &[[f32; 3]; 16]) -> usize {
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
pub fn classify_nominal(colors: &[[f32; 3]]) -> Vec<u8> {
    let palette = palette_f32();
    colors.iter().map(|c| nearest(c, &palette) as u8).collect()
}

/// Fallback: run k-means on this frame's tile colors, starting from the
/// palette, then map the converged centers back to palette indices.
///
/// Returns `None` if two centers collapse onto the same palette color, which
/// means the grouping is not trustworthy.
pub fn classify_adaptive(colors: &[[f32; 3]]) -> Option<Vec<u8>> {
    let palette = palette_f32();
    let mut centers = palette;
    let mut labels = vec![0u8; colors.len()];

    for _ in 0..10 {
        for (i, c) in colors.iter().enumerate() {
            labels[i] = nearest(c, &centers) as u8;
        }

        let mut sums = [[0f32; 3]; 16];
        let mut counts = [0usize; 16];
        for (i, &label) in labels.iter().enumerate() {
            let k = label as usize;
            counts[k] += 1;
            for ch in 0..3 {
                sums[k][ch] += colors[i][ch];
            }
        }

        let mut new_centers = centers;
        for k in 0..16 {
            if counts[k] > 0 {
                for ch in 0..3 {
                    new_centers[k][ch] = sums[k][ch] / counts[k] as f32;
                }
            }
        }

        // numpy.allclose(new, centers, atol=0.02) with its default rtol=1e-5.
        let converged = (0..16).all(|k| {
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

    let mut mapping = [0u8; 16];
    let mut seen = 0u32;
    for k in 0..16 {
        let m = nearest(&centers[k], &palette);
        mapping[k] = m as u8;
        seen |= 1u32 << m;
    }
    if seen.count_ones() < 16 {
        return None;
    }
    Some(labels.iter().map(|&l| mapping[l as usize]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nominal_classification_is_identity() {
        let colors = palette_f32();
        assert_eq!(classify_nominal(&colors), (0..16).collect::<Vec<u8>>());
    }

    #[test]
    fn adaptive_classification_recovers_shifted_colors() {
        // Simulate a global color shift (e.g. a range/color-matrix mismatch).
        let shifted: Vec<[f32; 3]> = palette_f32()
            .iter()
            .map(|c| [c[0] * 0.85 + 5.0, c[1] * 0.85 + 5.0, c[2] * 0.85 + 5.0])
            .collect();
        assert_eq!(
            classify_adaptive(&shifted).unwrap(),
            (0..16).collect::<Vec<u8>>()
        );
    }
}
