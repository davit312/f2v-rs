//! Frame layout derived deterministically from video size, tile mode and ECC.

use anyhow::{bail, Result};
use clap::ValueEnum;

pub const DEFAULT_W: usize = 1920;
pub const DEFAULT_H: usize = 1080;
pub const DEFAULT_FPS: u32 = 30;

/// Tile size and color alphabet.
///
/// The 16x16 mode is the original layout (16 colors = 4 bits/tile).  The 8x8
/// mode uses 4 colors = 2 bits/tile and carries twice the payload per frame.
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum TileMode {
    /// 16x16 pixels, 16 colors, 4 bits per tile (default)
    #[value(name = "16x16")]
    Standard,
    /// 8x8 pixels, 4 colors, 2 bits per tile
    #[value(name = "8x8")]
    Dense,
}

impl TileMode {
    pub fn cell(self) -> usize {
        match self {
            TileMode::Standard => 16,
            TileMode::Dense => 8,
        }
    }

    pub fn bits(self) -> usize {
        match self {
            TileMode::Standard => 4,
            TileMode::Dense => 2,
        }
    }

    pub fn colors(self) -> usize {
        match self {
            TileMode::Standard => 16,
            TileMode::Dense => 4,
        }
    }

    pub fn sample_half(self) -> usize {
        match self {
            TileMode::Standard => 4,
            TileMode::Dense => 3,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            TileMode::Standard => "16x16",
            TileMode::Dense => "8x8",
        }
    }
}

/// Error-correction strength.  The fraction is how much of each Reed-Solomon
/// block is parity, rounded down to an even number of symbols.
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum Ecc {
    Low,
    Medium,
    High,
    Ultra,
}

impl Ecc {
    pub fn fraction(self) -> f64 {
        match self {
            Ecc::Low => 0.100,
            Ecc::Medium => 0.147,
            Ecc::High => 0.195,
            Ecc::Ultra => 0.292,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Ecc::Low => "low",
            Ecc::Medium => "medium",
            Ecc::High => "high",
            Ecc::Ultra => "ultra",
        }
    }
}

/// Everything about how bytes are placed in one frame.  Both encoder and
/// decoder derive this from (width, height, tile mode, ecc) only.
#[derive(Debug, Clone)]
pub struct Layout {
    pub width: usize,
    pub height: usize,
    pub mode: TileMode,
    pub cell: usize,
    pub cols: usize,
    pub rows: usize,
    pub cells: usize,
    /// Coded bytes per frame (all RS blocks concatenated).
    pub f: usize,
    /// RS codeword length (data + parity) per block.
    pub sizes: Vec<usize>,
    /// Parity bytes per block.
    pub nsyms: Vec<usize>,
    /// Message bytes per block.
    pub ks: Vec<usize>,
    /// Total message bytes per frame (payload + 8 byte frame header).
    pub k: usize,
    /// Payload bytes per frame.
    pub p: usize,
    /// Symbol permutation: logical symbol i lives at physical cell `idx[i]`.
    pub idx: Vec<usize>,
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// Odd stride coprime with `m`, near the golden ratio, to scatter consecutive
/// symbols across the frame so local damage doesn't hit one RS block.
fn stride_for(m: usize) -> usize {
    let mut s = (((m as f64) * 0.6180339887498949) as usize).max(1) | 1;
    while gcd(s, m) != 1 {
        s += 2;
        if s >= m {
            s -= m;
        }
    }
    s
}

pub fn make_layout(width: usize, height: usize, ecc: Ecc, mode: TileMode) -> Result<Layout> {
    let cell = mode.cell();
    let cols = width / cell;
    let rows = height / cell;
    if cols < 1 || rows < 1 {
        bail!("video {width}x{height} is too small for {cell}x{cell} tiles");
    }
    let cells = cols * rows;
    let f = (cells * mode.bits()) / 8;
    if f < 48 {
        bail!("video is too small");
    }

    // Split the coded bytes into RS blocks no longer than 255 bytes (GF(256)).
    let b = f.div_ceil(255).max(1);
    let sizes: Vec<usize> = (0..b).map(|i| f / b + usize::from(i < f % b)).collect();

    let frac = ecc.fraction();
    let nsyms: Vec<usize> = sizes
        .iter()
        .map(|&n| (((n as f64 * frac) as usize) / 2 * 2).max(2))
        .collect();
    let ks: Vec<usize> = sizes.iter().zip(&nsyms).map(|(&n, &ns)| n - ns).collect();
    let k: usize = ks.iter().sum();
    let p = k.saturating_sub(8);
    if p < 16 || ks.iter().any(|&k| k <= 8) {
        bail!("video is too small for this ECC level");
    }

    let stride = stride_for(cells);
    let idx: Vec<usize> = (0..cells).map(|i| (i * stride) % cells).collect();

    Ok(Layout {
        width,
        height,
        mode,
        cell,
        cols,
        rows,
        cells,
        f,
        sizes,
        nsyms,
        ks,
        k,
        p,
        idx,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_1080p_standard_all_ecc() {
        // 4020 coded bytes split into 16 blocks: 4 of 252 bytes, 12 of 251.
        let cases = [
            (Ecc::Low, 24, 228, 227, 3636, 3628),
            (Ecc::Medium, 36, 216, 215, 3444, 3436),
            (Ecc::High, 48, 204, 203, 3252, 3244),
            (Ecc::Ultra, 72, 180, 179, 2868, 2860),
        ];
        for (ecc, nsym, k0, k1, total_k, p) in cases {
            let l = make_layout(1920, 1080, ecc, TileMode::Standard).unwrap();
            assert_eq!(l.mode, TileMode::Standard);
            assert_eq!((l.cols, l.rows, l.cells), (120, 67, 8040));
            assert_eq!((l.cell, l.f), (16, 4020));
            assert_eq!(l.sizes.len(), 16);
            assert_eq!(l.sizes.iter().sum::<usize>(), 4020);
            assert_eq!(&l.sizes[..4], &[252; 4]);
            assert_eq!(&l.sizes[4..], &[251; 12]);
            assert!(l.sizes.iter().all(|&n| n <= 255));
            assert!(l.nsyms.iter().all(|&ns| ns == nsym));
            assert_eq!(l.ks[0], k0);
            assert_eq!(*l.ks.last().unwrap(), k1);
            assert_eq!((l.k, l.p), (total_k, p));
            assert_eq!(l.idx.len(), 8040);
            assert_eq!(l.idx[0], 0);
        }
    }

    #[test]
    fn layout_1080p_dense_all_ecc() {
        // 8100 coded bytes split into 32 blocks: 4 of 254 bytes, 28 of 253.
        let cases = [
            (Ecc::Low, 24, 230, 229, 7332, 7324),
            (Ecc::Medium, 36, 218, 217, 6948, 6940),
            (Ecc::High, 48, 206, 205, 6564, 6556),
            (Ecc::Ultra, 74, 180, 181, 5788, 5780),
        ];
        for (ecc, nsym, k0, k1, total_k, p) in cases {
            let l = make_layout(1920, 1080, ecc, TileMode::Dense).unwrap();
            assert_eq!(l.mode, TileMode::Dense);
            assert_eq!((l.cols, l.rows, l.cells), (240, 135, 32400));
            assert_eq!((l.cell, l.f), (8, 8100));
            assert_eq!(l.sizes.len(), 32);
            assert_eq!(l.sizes.iter().sum::<usize>(), 8100);
            assert_eq!(&l.sizes[..4], &[254; 4]);
            assert_eq!(&l.sizes[4..], &[253; 28]);
            assert!(l.sizes.iter().all(|&n| n <= 255));
            if ecc == Ecc::Ultra {
                assert_eq!(&l.nsyms[..4], &[74; 4]);
                assert_eq!(&l.nsyms[4..], &[72; 28]);
            } else {
                assert!(l.nsyms.iter().all(|&ns| ns == nsym));
            }
            assert_eq!(l.ks[0], k0);
            assert_eq!(*l.ks.last().unwrap(), k1);
            assert_eq!((l.k, l.p), (total_k, p));
            assert_eq!(l.idx.len(), 32400);
            assert_eq!((l.idx[0], l.idx[1], l.idx[2]), (0, 20027, 7654));
        }
    }

    #[test]
    fn layout_1080p_permutation() {
        let l = make_layout(1920, 1080, Ecc::High, TileMode::Standard).unwrap();
        assert_eq!((l.idx[1], l.idx[2]), (4969, 1898));
        // The permutation must visit every cell exactly once.
        let mut seen = vec![false; l.cells];
        for &p in &l.idx {
            assert!(!seen[p]);
            seen[p] = true;
        }
        assert!(seen.into_iter().all(|s| s));
    }

    #[test]
    fn layout_720p_high() {
        let l = make_layout(1280, 720, Ecc::High, TileMode::Standard).unwrap();
        assert_eq!((l.cols, l.rows, l.cells), (80, 45, 3600));
        assert_eq!(l.f, 1800);
        assert_eq!(l.sizes, vec![225; 8]);
        assert_eq!(l.nsyms, vec![42; 8]);
        assert_eq!(l.ks, vec![183; 8]);
        assert_eq!((l.k, l.p), (1464, 1456));
        assert_eq!((l.idx[1], l.idx[2]), (2227, 854));
    }

    #[test]
    fn too_small_video_is_rejected() {
        for mode in [TileMode::Standard, TileMode::Dense] {
            assert!(make_layout(16, 16, Ecc::High, mode).is_err());
            assert!(make_layout(64, 16, Ecc::High, mode).is_err());
        }
    }
}
