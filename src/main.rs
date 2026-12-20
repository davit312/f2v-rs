//! f2v - store a file inside a video as a grid of 16 colors, for YouTube.
//!
//! Each 16x16 pixel tile carries one of 16 colors = 4 bits per tile (a base-16
//! symbol).  The data is protected with Reed-Solomon error correction, a CRC
//! per frame, a frame sequence number and a SHA-256 of the whole file, so lossy
//! re-encoding by YouTube can be corrected.
//!
//! This is a Rust port of `f2v.py`.  The only intentional difference is the
//! tile size: 16x16 pixels instead of 48x48.
//!
//! Usage:
//!     f2v encode FILE OUT.mp4
//!     f2v decode OUT_VIDEO FILE

mod decode;
mod encode;
mod ffmpeg;
mod frame;
mod layout;
mod palette;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    version,
    about = "Store a file inside a video as a grid of 16 colors, for YouTube."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Encode a file into a color-grid video
    Encode(encode::Args),
    /// Recover the file from a video
    Decode(decode::Args),
}

fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Encode(args) => encode::run(args),
        Command::Decode(args) => decode::run(args),
    };
    if let Err(err) = result {
        // `{err:#}` prints the whole anyhow chain ("outer: inner").
        eprintln!("f2v: error: {err:#}");
        std::process::exit(1);
    }
}

/// Format a byte count the same way as Python's `human()` helper.
fn human(mut n: f64) -> String {
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if n < 1024.0 || unit == "TiB" {
            return if unit == "B" {
                format!("{} B", n as u64)
            } else {
                format!("{n:.1} {unit}")
            };
        }
        n /= 1024.0;
    }
    unreachable!()
}
