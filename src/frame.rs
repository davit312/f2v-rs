//! On-wire format: 2- or 4-bit symbols, YTF2 metadata header, frame framing
//! and the Reed-Solomon wrapper.
//!
//! Bitstream conventions match the Python version: bytes are packed MSB-first,
//! and all multi-byte integers are big-endian.

use std::collections::HashMap;

use anyhow::{anyhow, bail, Result};
use reed_solomon::{Decoder, Encoder};

use crate::layout::{Layout, TileMode};

pub const META_MAGIC: &[u8; 4] = b"YTF2";
/// 4 (magic) + 8 (size) + 32 (sha256) + 2 (name length) = 46 bytes.
pub const META_FIXED_LEN: usize = 46;

// ---------------------------------------------------------------------------
// Bytes <-> color symbols
// ---------------------------------------------------------------------------
//
// Symbols pack MSB-first into coded bytes: 2 symbols of 4 bits per byte in
// 16x16 mode, or 4 symbols of 2 bits per byte in 8x8 mode.  Missing trailing
// symbols pad with zero.

/// Expand coded bytes into one palette index per cell.
pub fn bytes_to_symbols(coded: &[u8], cells: usize, mode: TileMode) -> Vec<u8> {
    let bits = mode.bits();
    let per_byte = 8 / bits;
    let mask = (1u8 << bits) - 1;
    assert!(
        coded.len() <= (cells * bits).div_ceil(8),
        "internal error: coded frame too large"
    );
    let mut symbols = Vec::with_capacity(cells);
    for i in 0..cells {
        let byte = coded.get(i / per_byte).copied().unwrap_or(0);
        let shift = 8 - bits * (i % per_byte + 1);
        symbols.push((byte >> shift) & mask);
    }
    symbols
}

/// Pack symbols into coded bytes, producing exactly `f` bytes.
pub fn symbols_to_bytes(symbols: &[u8], f: usize, mode: TileMode) -> Vec<u8> {
    let bits = mode.bits();
    let per_byte = 8 / bits;
    let mask = (1u8 << bits) - 1;
    let mut out = vec![0u8; f];
    for (j, byte) in out.iter_mut().enumerate() {
        let mut value = 0u8;
        for k in 0..per_byte {
            let sym = symbols.get(j * per_byte + k).copied().unwrap_or(0) & mask;
            value = (value << bits) | sym;
        }
        *byte = value;
    }
    out
}

// ---------------------------------------------------------------------------
// YTF2 metadata header
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Meta {
    pub name: String,
    pub size: u64,
    pub sha: [u8; 32],
}

/// Build the header `>4sQ32sH` + filename (truncated to 255 bytes).
pub fn pack_meta(size: u64, sha: &[u8; 32], name: &[u8]) -> Vec<u8> {
    let name = &name[..name.len().min(255)];
    let mut out = Vec::with_capacity(META_FIXED_LEN + name.len());
    out.extend_from_slice(META_MAGIC);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(sha);
    out.extend_from_slice(&(name.len() as u16).to_be_bytes());
    out.extend_from_slice(name);
    out
}

/// Try to parse a header from the start of `buf`.
///
/// - `Ok(None)` means more bytes are needed (or the buffer is too short).
/// - `Ok(Some((meta, offset)))` returns the parsed header and header length.
/// - `Err` means the magic bytes were wrong.
pub fn parse_meta(buf: &[u8]) -> Result<Option<(Meta, usize)>> {
    if buf.len() < META_FIXED_LEN {
        return Ok(None);
    }
    if &buf[0..4] != META_MAGIC {
        bail!("decoded data has a bad magic value (wrong video/resolution?)");
    }
    let size = u64::from_be_bytes(buf[4..12].try_into().unwrap());
    let mut sha = [0u8; 32];
    sha.copy_from_slice(&buf[12..44]);
    let name_len = u16::from_be_bytes(buf[44..46].try_into().unwrap()) as usize;
    let total = META_FIXED_LEN + name_len;
    if buf.len() < total {
        return Ok(None);
    }
    let mut name = String::from_utf8_lossy(&buf[META_FIXED_LEN..total]).into_owned();
    if name.is_empty() {
        name = "output.bin".to_string();
    }
    Ok(Some((Meta { name, size, sha }, total)))
}

// ---------------------------------------------------------------------------
// Frame framing + Reed-Solomon
// ---------------------------------------------------------------------------

/// Build one frame's RS message and encode every block.
///
/// Message layout: `seq (4 bytes BE) || chunk (P bytes) || crc32(seq||chunk) (4 bytes BE)`.
/// Returns `F` coded bytes: the concatenated RS codewords.
pub fn encode_frame_data(
    seq: u32,
    chunk: &[u8],
    lay: &Layout,
    encoders: &HashMap<usize, Encoder>,
) -> Result<Vec<u8>> {
    if chunk.len() != lay.p {
        bail!("internal error: frame chunk size mismatch");
    }
    let mut data = Vec::with_capacity(lay.k);
    data.extend_from_slice(&seq.to_be_bytes());
    data.extend_from_slice(chunk);
    let crc = crc32fast::hash(&data);
    data.extend_from_slice(&crc.to_be_bytes());
    if data.len() != lay.k {
        bail!("internal error: frame payload size mismatch");
    }

    let mut coded = Vec::with_capacity(lay.f);
    let mut pos = 0usize;
    for i in 0..lay.sizes.len() {
        let k = lay.ks[i];
        let ns = lay.nsyms[i];
        let n = lay.sizes[i];
        let msg = &data[pos..pos + k];
        pos += k;

        let encoder = encoders
            .get(&ns)
            .ok_or_else(|| anyhow!("internal error: no RS encoder for {ns} parity bytes"))?;
        let encoded = encoder.encode(msg);
        if encoded.data().len() != k || encoded.ecc().len() != ns || k + ns != n {
            bail!("internal error: Reed-Solomon block length mismatch");
        }
        coded.extend_from_slice(encoded.data());
        coded.extend_from_slice(encoded.ecc());
    }
    if coded.len() != lay.f {
        bail!("internal error: coded frame size mismatch");
    }
    Ok(coded)
}

/// Decode `f` coded bytes into a list of block messages (or `None` if any
/// block has too many errors).
pub fn decode_blocks(
    coded: &[u8],
    lay: &Layout,
    decoders: &HashMap<usize, Decoder>,
) -> Option<Vec<u8>> {
    let mut data = Vec::with_capacity(lay.k);
    let mut pos = 0usize;
    for i in 0..lay.sizes.len() {
        let n = lay.sizes[i];
        let ns = lay.nsyms[i];
        let k = lay.ks[i];
        let block = &coded[pos..pos + n];
        pos += n;

        let decoder = decoders.get(&ns)?;
        // `correct` expects the full codeword and returns the corrected message.
        let corrected = decoder.correct(block, None).ok()?;
        if corrected.data().len() != k {
            return None;
        }
        data.extend_from_slice(corrected.data());
    }
    if data.len() != lay.k {
        return None;
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nibble_packing_roundtrip() {
        assert_eq!(
            bytes_to_symbols(&[0x48, 0x69], 4, TileMode::Standard),
            vec![4, 8, 6, 9]
        );
        assert_eq!(
            symbols_to_bytes(&[4, 8, 6, 9], 2, TileMode::Standard),
            vec![0x48, 0x69]
        );
    }

    #[test]
    fn quaternary_packing_roundtrip() {
        assert_eq!(
            bytes_to_symbols(&[0b00_01_10_11], 4, TileMode::Dense),
            vec![0, 1, 2, 3]
        );
        assert_eq!(
            symbols_to_bytes(&[0, 1, 2, 3], 1, TileMode::Dense),
            vec![0b00_01_10_11]
        );
    }

    #[test]
    fn packing_pads_partial_bytes() {
        assert_eq!(
            bytes_to_symbols(&[0xab], 3, TileMode::Standard),
            vec![0xa, 0xb, 0]
        );
        assert_eq!(
            symbols_to_bytes(&[0xa, 0xb, 0xf], 1, TileMode::Standard),
            vec![0xab]
        );
        assert_eq!(
            bytes_to_symbols(&[0b11_10_01_00], 3, TileMode::Dense),
            vec![3, 2, 1]
        );
        assert_eq!(
            symbols_to_bytes(&[3, 2, 1], 1, TileMode::Dense),
            vec![0b11_10_01_00]
        );
    }

    #[test]
    fn rs_codeword_matches_python_reedsolo() {
        // Vector generated with the Python script's RSCodec(42).encode(msg).
        let msg: Vec<u8> = (0..178).map(|i| (i % 256) as u8).collect();
        let encoded = Encoder::new(42).encode(&msg);
        let mut codeword = Vec::with_capacity(220);
        codeword.extend_from_slice(encoded.data());
        codeword.extend_from_slice(encoded.ecc());
        assert_eq!(codeword.len(), 220);

        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(&codeword);
        assert_eq!(
            format!("{digest:x}"),
            "d6c1ed7ba3107d954a93e4ce0f2daa6b1eef404819015fc14f3dc0de58937bdc"
        );
    }

    #[test]
    fn rs_corrects_errors() {
        let msg: Vec<u8> = (0..178).map(|i| (i % 256) as u8).collect();
        let enc = Encoder::new(42);
        let dec = Decoder::new(42);
        let mut corrupted: Vec<u8> = {
            let e = enc.encode(&msg);
            let mut v = Vec::new();
            v.extend_from_slice(e.data());
            v.extend_from_slice(e.ecc());
            v
        };
        for i in 0..21 {
            corrupted[i * 7] ^= 0x5a;
        }
        let corrected = dec.correct(&corrupted, None).unwrap();
        assert_eq!(corrected.data(), &msg[..]);
    }

    #[test]
    fn crc_matches_python_zlib() {
        // Vector generated with Python: zlib.crc32(struct.pack(">I", 0) + chunk).
        let chunk: Vec<u8> = (0..348).map(|i| ((i * 7) % 256) as u8).collect();
        let mut pre = Vec::new();
        pre.extend_from_slice(&0u32.to_be_bytes());
        pre.extend_from_slice(&chunk);
        assert_eq!(crc32fast::hash(&pre), 0x2161_0d6d);
    }

    #[test]
    fn meta_roundtrip() {
        let sha = [0xab; 32];
        let hdr = pack_meta(1234, &sha, "ünï.txt".as_bytes());
        assert_eq!(hdr.len(), META_FIXED_LEN + "ünï.txt".len());
        let (meta, used) = parse_meta(&hdr).unwrap().unwrap();
        assert_eq!(used, hdr.len());
        assert_eq!(meta.size, 1234);
        assert_eq!(meta.sha, sha);
        assert_eq!(meta.name, "ünï.txt");
    }

    #[test]
    fn meta_is_incremental() {
        let hdr = pack_meta(0, &[0u8; 32], b"a.bin");
        assert!(parse_meta(&hdr[..10]).unwrap().is_none());
        assert!(parse_meta(&hdr[..META_FIXED_LEN + 2]).unwrap().is_none());
        assert!(parse_meta(&hdr).unwrap().is_some());
    }
}
