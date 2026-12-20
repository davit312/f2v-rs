//! Thin wrappers around ffmpeg / ffprobe.

use std::path::Path;
use std::process::{Child, Command, Stdio};

use anyhow::{bail, Context, Result};

/// Make sure both tools are runnable before doing any real work.
pub fn require_tools() -> Result<()> {
    for tool in ["ffmpeg", "ffprobe"] {
        let ok = Command::new(tool)
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !ok {
            bail!("'{tool}' not found on PATH");
        }
    }
    Ok(())
}

/// Ask ffprobe for the first video stream's coded width and height.
pub fn probe_video(path: &Path) -> Result<(usize, usize)> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "csv=p=0:s=x",
        ])
        .arg(path)
        .output()
        .with_context(|| format!("could not probe {}", path.display()))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        bail!("could not probe {}: {}", path.display(), err.trim());
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        bail!("no video stream in {}", path.display());
    }
    let parsed = line.split_once('x').and_then(|(w, h)| {
        let w: usize = w.trim().parse().ok()?;
        let h: usize = h.trim().parse().ok()?;
        Some((w, h))
    });
    match parsed {
        Some(dims) => Ok(dims),
        None => bail!(
            "could not probe {}: unexpected ffprobe output {:?}",
            path.display(),
            line
        ),
    }
}

/// Start `ffmpeg` decoding `video` to raw rgb24 frames on stdout.
pub fn spawn_decoder(video: &Path) -> Result<Child> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-i"]).arg(video).args([
        "-map",
        "0:v:0",
        "-fps_mode",
        "passthrough",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "pipe:1",
    ]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.spawn()
        .with_context(|| format!("failed to run ffmpeg on {}", video.display()))
}
