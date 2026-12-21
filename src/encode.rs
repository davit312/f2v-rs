//! Encoder: file -> raw RGB frames -> ffmpeg -> video.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use anyhow::{bail, Context, Result};
use reed_solomon::Encoder;
use sha2::{Digest, Sha256};

use crate::frame;
use crate::layout::{make_layout, Ecc, Layout, TileMode, DEFAULT_FPS, DEFAULT_H, DEFAULT_W};
use crate::palette::palette;
use crate::{ffmpeg, human};

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    /// VP9 (libvpx-vp9) - small files, great resilience; use a .webm output
    Vp9,
    /// AV1 (SVT-AV1) - small files, slower; use a .mp4 output
    Av1,
    /// H.264 (libx264) - fast but large at lossless-ish CRF; use --crf
    X264,
}

impl Codec {
    fn name(self) -> &'static str {
        match self {
            Codec::Vp9 => "vp9",
            Codec::Av1 => "av1",
            Codec::X264 => "x264",
        }
    }
}

#[derive(clap::Args, Debug)]
pub struct Args {
    /// File to encode
    pub input: PathBuf,
    /// Output video, e.g. out.webm (vp9) or out.mp4 (av1/x264)
    pub output: PathBuf,
    /// Video width in pixels
    #[arg(long, default_value_t = DEFAULT_W)]
    pub width: usize,
    /// Video height in pixels
    #[arg(long, default_value_t = DEFAULT_H)]
    pub height: usize,
    /// Video frame rate
    #[arg(long, default_value_t = DEFAULT_FPS)]
    pub fps: u32,
    /// Reed-Solomon strength
    #[arg(long, value_enum, default_value_t = Ecc::High)]
    pub ecc: Ecc,
    /// Tile layout and palette: 16x16 (16 colors, default) or 8x8 (4 colors)
    #[arg(long, value_enum, default_value_t = TileMode::Standard)]
    pub mode: TileMode,
    /// Video codec for the source file
    #[arg(long, value_enum, default_value_t = Codec::Vp9)]
    pub codec: Codec,
    /// Target bitrate for vp9/av1, e.g. 3M or 2500k
    #[arg(long, default_value = "3M")]
    pub bitrate: String,
    /// x264 quality (lower = better; only used with --codec x264)
    #[arg(long, default_value_t = 14)]
    pub crf: u32,
    /// Overwrite the output video if it exists
    #[arg(short, long)]
    pub force: bool,
}

pub fn run(args: Args) -> Result<()> {
    ffmpeg::require_tools()?;
    if !args.input.is_file() {
        bail!("input file not found: {}", args.input.display());
    }
    if args.output.exists() && !args.force {
        bail!("output exists (use --force): {}", args.output.display());
    }
    if args.width * args.height > DEFAULT_W * DEFAULT_H {
        bail!("resolution above HD (1920x1080) is not allowed");
    }
    if !args.width.is_multiple_of(2) || !args.height.is_multiple_of(2) {
        bail!("width and height must be even");
    }

    let lay = make_layout(args.width, args.height, args.ecc, args.mode)?;
    if lay.p < 64 {
        bail!("resolution too small");
    }

    let size = fs::metadata(&args.input)
        .with_context(|| format!("cannot stat {}", args.input.display()))?
        .len();
    let raw_name = args
        .input
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let digest = sha256_file(&args.input)?;
    let header = frame::pack_meta(size, &digest, raw_name.as_bytes());
    let total_stream = header.len() as u64 + size;
    let frames = total_stream.div_ceil(lay.p as u64).max(1);

    eprintln!(
        "grid:    {} x {} tiles of {}px ({} cells/frame, {} bits each, mode={})",
        lay.cols,
        lay.rows,
        lay.cell,
        lay.cells,
        lay.mode.bits(),
        lay.mode.name()
    );
    eprintln!(
        "payload: {} bytes/frame = {:.2} KiB/s at {} fps, ecc={}",
        lay.p,
        lay.p as f64 * args.fps as f64 / 1024.0,
        args.fps,
        args.ecc.name()
    );
    eprintln!(
        "encoding {} -> {} frames ({:.1} s video)",
        human(size as f64),
        frames,
        frames as f64 / args.fps as f64
    );
    match args.codec {
        Codec::Vp9 | Codec::Av1 => {
            eprintln!(
                "video:   codec={}, bitrate={}",
                args.codec.name(),
                args.bitrate
            );
        }
        Codec::X264 => {
            eprintln!("video:   codec=x264, crf={}", args.crf);
        }
    }

    // One RS encoder per distinct parity length (usually just one).
    let mut encoders: HashMap<usize, Encoder> = HashMap::new();
    for &ns in &lay.nsyms {
        encoders.entry(ns).or_insert_with(|| Encoder::new(ns));
    }

    let mut cmd = encoder_command(&args.output, &lay, args.fps, &args);
    let mut child = cmd.spawn().context("failed to start ffmpeg")?;
    let mut stdin = BufWriter::new(child.stdin.take().context("ffmpeg stdin was not piped")?);
    // Drain stderr on a thread so a chatty ffmpeg can never fill the pipe and
    // deadlock while we are still writing frames to stdin.
    let stderr_thread = child.stderr.take().map(|mut err| {
        thread::spawn(move || {
            let mut text = String::new();
            let _ = err.read_to_string(&mut text);
            text
        })
    });

    let write_result = write_frames(&mut stdin, &args, &lay, &header, frames, &encoders);
    drop(stdin); // close pipe so ffmpeg sees EOF and finishes the file

    let err_text = stderr_thread
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    let status = child.wait().context("failed to wait for ffmpeg")?;
    eprint!("{}\r", " ".repeat(50)); // clear the progress line

    if let Err(err) = write_result {
        let _ = fs::remove_file(&args.output);
        return Err(err);
    }
    if !status.success() {
        let _ = fs::remove_file(&args.output);
        let code = status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".to_string());
        bail!("ffmpeg failed ({}): {}", code, err_text.trim());
    }

    let out_size = fs::metadata(&args.output).map(|m| m.len()).unwrap_or(0);
    eprintln!(
        "wrote {}: {}, {} frames",
        args.output.display(),
        human(out_size as f64),
        frames
    );
    Ok(())
}

fn sha256_file(path: &Path) -> Result<[u8; 32]> {
    let mut file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

/// Pipe every frame to ffmpeg's stdin.
///
/// `BrokenPipe` is not an error here: it just means ffmpeg exited early, and
/// the caller reports its exit status and stderr.
fn write_frames<W: Write>(
    stdin: &mut W,
    args: &Args,
    lay: &Layout,
    header: &[u8],
    frames: u64,
    encoders: &HashMap<usize, Encoder>,
) -> Result<()> {
    let mut file =
        File::open(&args.input).with_context(|| format!("cannot open {}", args.input.display()))?;
    // The stream is header + file bytes, consumed lay.p bytes per frame.
    let mut pending: Vec<u8> = header.to_vec();
    let mut scratch = vec![0u8; 64 * 1024];
    let mut frame_buf = vec![0u8; lay.width * lay.height * 3];
    let step = (frames / 10).max(1);

    for idx in 0..frames {
        while pending.len() < lay.p {
            let want = (lay.p - pending.len()).min(scratch.len());
            let n = file.read(&mut scratch[..want])?;
            if n == 0 {
                break;
            }
            pending.extend_from_slice(&scratch[..n]);
        }
        if pending.len() < lay.p {
            pending.resize(lay.p, 0); // zero-pad the final frame
        }
        let chunk: Vec<u8> = pending.drain(..lay.p).collect();

        let coded = frame::encode_frame_data(idx as u32, &chunk, lay, encoders)?;
        let logical = frame::bytes_to_symbols(&coded, lay.cells, lay.mode);
        render_frame(&logical, lay, &mut frame_buf);

        if let Err(err) = stdin.write_all(&frame_buf) {
            if err.kind() == std::io::ErrorKind::BrokenPipe {
                return Ok(());
            }
            return Err(err).context("failed to write video frame to ffmpeg");
        }

        if (idx + 1) % step == 0 || idx + 1 == frames {
            let pct = 100.0 * (idx + 1) as f64 / frames as f64;
            eprint!("\r  {:5.1}%  frame {}/{}", pct, idx + 1, frames);
        }
    }

    if let Err(err) = stdin.flush() {
        if err.kind() != std::io::ErrorKind::BrokenPipe {
            return Err(err).context("failed to flush frame data to ffmpeg");
        }
    }
    Ok(())
}

/// Paint logical symbols into a raw RGB24 frame buffer.
///
/// The spatial permutation is applied here: logical symbol `i` is drawn at
/// physical cell `lay.idx[i]`.  Anything outside the tile grid stays black.
fn render_frame(symbols: &[u8], lay: &Layout, frame: &mut [u8]) {
    debug_assert_eq!(symbols.len(), lay.cells);
    frame.fill(0);
    let row_bytes = lay.width * 3;
    let palette = palette(lay.mode);

    for (logical_i, &sym) in symbols.iter().enumerate() {
        let phys = lay.idx[logical_i];
        let pr = phys / lay.cols;
        let pc = phys % lay.cols;
        let color = palette[sym as usize];

        let y0 = pr * lay.cell;
        let x0 = pc * lay.cell;
        for dy in 0..lay.cell {
            let start = (y0 + dy) * row_bytes + x0 * 3;
            let row = &mut frame[start..start + lay.cell * 3];
            let (pixels, _) = row.as_chunks_mut::<3>();
            for px in pixels {
                *px = color;
            }
        }
    }
}

fn encoder_command(out: &Path, lay: &Layout, fps: u32, args: &Args) -> Command {
    let size = format!("{}x{}", lay.width, lay.height);
    let fps_s = fps.to_string();
    let crf_s = args.crf.to_string();
    let gop = (fps * 2).to_string();

    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-v",
        "error",
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        &size,
        "-r",
        &fps_s,
        "-i",
        "pipe:0",
        "-vf",
        "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p",
    ]);

    match args.codec {
        Codec::X264 => {
            cmd.args([
                "-c:v",
                "libx264",
                "-preset",
                "medium",
                "-crf",
                &crf_s,
                "-profile:v",
                "high",
                "-g",
                &gop,
            ]);
        }
        Codec::Vp9 => {
            cmd.args([
                "-c:v",
                "libvpx-vp9",
                "-b:v",
                &args.bitrate,
                "-deadline",
                "good",
            ]);
            // The dense 8x8 grid needs the slower screen-content mode to keep
            // its bitrate down; the standard 16x16 mode keeps the fast preset.
            if lay.mode == TileMode::Dense {
                cmd.args(["-cpu-used", "0", "-tune-content", "screen"]);
            } else {
                cmd.args(["-cpu-used", "4"]);
            }
            cmd.args(["-row-mt", "1", "-g", &gop]);
        }
        Codec::Av1 => {
            cmd.args([
                "-c:v",
                "libsvtav1",
                "-preset",
                "8",
                "-b:v",
                &args.bitrate,
                "-g",
                &gop,
            ]);
        }
    }

    cmd.args([
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-color_range",
        "tv",
        "-an",
    ]);
    // WebM doesn't understand the MP4 faststart flag.
    if args.codec != Codec::Vp9 {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    cmd
}
