//! Decoder: video -> ffmpeg raw frames -> symbols -> bytes -> original file.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::thread;

use anyhow::{anyhow, bail, Context, Result};
use reed_solomon::Decoder;
use sha2::{Digest, Sha256};

use crate::frame::{self, Meta};
use crate::layout::{make_layout, Ecc, Layout, TileMode};
use crate::palette::{classify_adaptive, classify_nominal, palette_f32, sample_cell_colors};
use crate::{ffmpeg, human};

/// Order in which auto-detection tries ECC levels.
const AUTO_ECC: [Ecc; 4] = [Ecc::High, Ecc::Ultra, Ecc::Medium, Ecc::Low];

#[derive(clap::Args, Debug)]
pub struct Args {
    /// Video to decode
    pub video: PathBuf,
    /// Where to write the recovered file
    pub output: PathBuf,
    /// Force an ECC level (default: auto-detect)
    #[arg(long, value_enum)]
    pub ecc: Option<Ecc>,
    /// Force a tile layout (default: auto-detect 16x16 or 8x8)
    #[arg(long, value_enum)]
    pub mode: Option<TileMode>,
    /// Overwrite the output file if it exists
    #[arg(short, long)]
    pub force: bool,
}

pub fn run(args: Args) -> Result<()> {
    ffmpeg::require_tools()?;
    if !args.video.is_file() {
        bail!("video not found: {}", args.video.display());
    }
    if args.output.exists() && !args.force {
        bail!("output exists (use --force): {}", args.output.display());
    }

    let (width, height) = ffmpeg::probe_video(&args.video)?;
    let eccs: Vec<Ecc> = match args.ecc {
        Some(ecc) => vec![ecc],
        None => AUTO_ECC.to_vec(),
    };
    let modes: Vec<TileMode> = match args.mode {
        Some(mode) => vec![mode],
        None => vec![TileMode::Standard, TileMode::Dense],
    };
    let mut choices = Vec::with_capacity(eccs.len() * modes.len());
    let mut first_err = None;
    for mode in modes {
        for &ecc in &eccs {
            match Choice::new(width, height, ecc, mode) {
                Ok(choice) => choices.push(choice),
                Err(err) => {
                    first_err.get_or_insert(err);
                }
            }
        }
    }
    if choices.is_empty() {
        return Err(first_err.unwrap_or_else(|| anyhow!("no valid layout for this video")));
    }
    eprintln!("video:   {}x{}", width, height);

    // Write to OUTPUT.part and rename only after full verification.
    let mut part = args.output.clone().into_os_string();
    part.push(".part");
    let part = PathBuf::from(part);

    let mut child = ffmpeg::spawn_decoder(&args.video)?;
    let mut stdout = child.stdout.take().context("ffmpeg stdout was not piped")?;
    let stderr_thread = child.stderr.take().map(|mut err| {
        thread::spawn(move || {
            let mut text = String::new();
            let _ = err.read_to_string(&mut text);
            text
        })
    });

    let outcome = decode_stream(&mut stdout, &choices, width, height, &part);

    // We usually finish before the end of the video; stop ffmpeg right away.
    let _ = child.kill();
    let _ = child.wait();
    if let Some(handle) = stderr_thread {
        let _ = handle.join();
    }

    match outcome {
        Ok(meta) => {
            if let Err(err) = fs::rename(&part, &args.output) {
                let _ = fs::remove_file(&part);
                return Err(err).with_context(|| {
                    format!(
                        "cannot rename {} to {}",
                        part.display(),
                        args.output.display()
                    )
                });
            }
            eprintln!(
                "restored {} ({}, original name: {})",
                args.output.display(),
                human(meta.size as f64),
                meta.name
            );
            Ok(())
        }
        Err(err) => {
            let _ = fs::remove_file(&part);
            Err(err)
        }
    }
}

/// One ECC candidate: layout + cached Reed-Solomon decoders.
struct Choice {
    ecc: Ecc,
    lay: Layout,
    decoders: HashMap<usize, Decoder>,
}

impl Choice {
    fn new(width: usize, height: usize, ecc: Ecc, mode: TileMode) -> Result<Self> {
        let lay = make_layout(width, height, ecc, mode)?;
        let mut decoders = HashMap::new();
        for &ns in &lay.nsyms {
            decoders.entry(ns).or_insert_with(|| Decoder::new(ns));
        }
        Ok(Choice { ecc, lay, decoders })
    }

    /// Undo the spatial permutation, parse symbols into coded bytes, RS-decode
    /// every block, check CRC, and return `(sequence number, payload chunk)`.
    fn attempt_decode(&self, symbols_phys: &[u8]) -> Option<(u32, Vec<u8>)> {
        debug_assert_eq!(symbols_phys.len(), self.lay.cells);

        // logical[i] = physical[idx[i]]
        let mut logical = vec![0u8; self.lay.cells];
        for (i, &phys) in self.lay.idx.iter().enumerate() {
            logical[i] = symbols_phys[phys];
        }
        let coded = frame::symbols_to_bytes(&logical, self.lay.f, self.lay.mode);
        let data = frame::decode_blocks(&coded, &self.lay, &self.decoders)?;
        if data.len() != self.lay.k {
            return None;
        }

        // Frame message: seq (4) || payload (P) || crc32 (4)
        let stored_crc = u32::from_be_bytes(data[self.lay.k - 4..].try_into().ok()?);
        if crc32fast::hash(&data[..self.lay.k - 4]) != stored_crc {
            return None;
        }
        let seq = u32::from_be_bytes(data[..4].try_into().ok()?);
        let chunk = data[4..self.lay.k - 4].to_vec();
        Some((seq, chunk))
    }
}

/// Try the nominal classifier on every candidate, then the k-means fallback.
fn decode_frame_colors(
    raw: &[u8],
    width: usize,
    choices: &[Choice],
    frame_no: u64,
) -> Result<(usize, u32, Vec<u8>)> {
    let mut sampled = Vec::with_capacity(choices.len());
    for choice in choices {
        let colors = sample_cell_colors(raw, width, &choice.lay);
        let palette = palette_f32(choice.lay.mode);
        sampled.push((colors, palette));
    }

    for (ci, choice) in choices.iter().enumerate() {
        let (colors, palette) = &sampled[ci];
        let nominal = classify_nominal(colors, palette);
        if let Some((idx, chunk)) = choice.attempt_decode(&nominal) {
            return Ok((ci, idx, chunk));
        }
    }
    for (ci, choice) in choices.iter().enumerate() {
        let (colors, palette) = &sampled[ci];
        if let Some(alt) = classify_adaptive(colors, palette) {
            if let Some((idx, chunk)) = choice.attempt_decode(&alt) {
                return Ok((ci, idx, chunk));
            }
        }
    }
    bail!(
        "could not decode video frame #{} (~{:.1}s). The video is too damaged or was \
         resized/re-encoded too aggressively. Download the original resolution version \
         and/or re-encode with --ecc ultra.",
        frame_no,
        frame_no as f64 / 30.0
    );
}

/// Read `buf.len()` bytes unless EOF arrives first.
fn read_full(reader: &mut impl Read, buf: &mut [u8]) -> std::io::Result<bool> {
    let mut got = 0usize;
    while got < buf.len() {
        match reader.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(got == buf.len())
}

fn decode_stream(
    stdout: &mut impl Read,
    choices: &[Choice],
    width: usize,
    height: usize,
    part: &Path,
) -> Result<Meta> {
    let frame_size = width * height * 3;
    let mut raw = vec![0u8; frame_size];
    let mut part_writer: Option<BufWriter<File>> = None;
    let mut meta_buf: Vec<u8> = Vec::new();
    let mut meta: Option<Meta> = None;
    let mut expected_idx: u32 = 0;
    let mut written: u64 = 0;
    let mut hasher = Sha256::new();
    let mut frame_no: u64 = 0;
    let mut chosen: Option<usize> = None;

    loop {
        if !read_full(stdout, &mut raw).context("failed to read decoded frames from ffmpeg")? {
            break; // end of video (or a truncated final frame)
        }
        let (idx, chunk) = match chosen {
            None => {
                // First decodable frame: try all mode/ECC candidates.
                let (ci, idx, chunk) = decode_frame_colors(&raw, width, choices, frame_no)?;
                chosen = Some(ci);
                let lay = &choices[ci].lay;
                eprintln!(
                    "format:  {} x {} tiles of {}px ({} colors), {} bytes/frame, ecc={}, mode={}",
                    lay.cols,
                    lay.rows,
                    lay.cell,
                    lay.mode.colors(),
                    lay.p,
                    choices[ci].ecc.name(),
                    lay.mode.name()
                );
                (idx, chunk)
            }
            Some(ci) => {
                // Once chosen, only try that layout (fast path).
                let (_, idx, chunk) =
                    decode_frame_colors(&raw, width, &choices[ci..=ci], frame_no)?;
                (idx, chunk)
            }
        };
        frame_no += 1;

        if idx < expected_idx {
            continue; // duplicate frame inserted during transcoding
        }
        if idx > expected_idx {
            bail!(
                "missing frame(s): expected #{}, got #{}. YouTube transcoding dropped \
                 frames; try uploading again.",
                expected_idx,
                idx
            );
        }
        expected_idx += 1;

        match meta.as_ref().map(|m| m.size) {
            None => {
                // Accumulate payload until the whole YTF2 header has arrived.
                meta_buf.extend_from_slice(&chunk);
                if let Some((m, meta_len)) = frame::parse_meta(&meta_buf)? {
                    let file = File::create(part)
                        .with_context(|| format!("cannot create {}", part.display()))?;
                    let mut writer = BufWriter::new(file);

                    // The first frames may include file bytes after the header.
                    let leftover = &meta_buf[meta_len..];
                    let take = (m.size.saturating_sub(written) as usize).min(leftover.len());
                    if take > 0 {
                        writer.write_all(&leftover[..take])?;
                        hasher.update(&leftover[..take]);
                        written += take as u64;
                    }
                    part_writer = Some(writer);
                    meta_buf.clear();
                    meta = Some(m);
                }
            }
            Some(size) => {
                let remaining = size.saturating_sub(written) as usize;
                let take = remaining.min(chunk.len());
                if take > 0 {
                    let writer = part_writer.as_mut().expect("writer exists with meta");
                    writer.write_all(&chunk[..take])?;
                    hasher.update(&chunk[..take]);
                    written += take as u64;
                }
            }
        }

        if let Some(m) = &meta {
            if written >= m.size {
                break;
            }
        }
    }

    let meta = meta.ok_or_else(|| {
        anyhow!(
            "video ended before any file metadata could be decoded. Is this an f2v video, \
             downloaded at the original resolution?"
        )
    })?;

    if written != meta.size {
        bail!(
            "video ended early: recovered {} of {} bytes (missing frame(s) after #{})",
            written,
            meta.size,
            expected_idx.saturating_sub(1)
        );
    }

    let writer = part_writer.as_mut().expect("writer exists with meta");
    writer.flush()?;
    let digest: [u8; 32] = hasher.finalize().into();
    if digest != meta.sha {
        bail!("SHA-256 mismatch: recovered data is corrupt");
    }
    Ok(meta)
}
