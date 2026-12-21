# f2v

Store any file inside a video as a grid of colored tiles, protected by
Reed-Solomon, per-frame CRC32, frame sequence numbers and a whole-file SHA-256,
so YouTube's lossy re-encoding can be corrected.

Two tile modes are available:

- `--mode 16x16` (**default**): 16x16 tiles, 16 colors, 4 bits per tile.
- `--mode 8x8`: 8x8 tiles, 4 colors (black, white, red, green), 2 bits per
  tile — twice the payload per frame, at the cost of needing more video
  bitrate.

## Build & run

```bash
cd f2v-rs
cargo build --release
cargo test

# encode a file (defaults: 1920x1080, 30 fps, ecc=high, codec=vp9, bitrate=3M,
# mode=16x16)
./target/release/f2v encode FILE out.webm

# dense mode: 8x8 tiles with 4 colors (2 bits/tile)
./target/release/f2v encode FILE out-dense.webm --mode 8x8 --bitrate 1.5M

# decode a video (tile mode and ECC are auto-detected)
./target/release/f2v decode out.webm FILE
./target/release/f2v decode out.webm FILE --mode 8x8   # force a mode if needed
```

Requires `ffmpeg` and `ffprobe` on `PATH`. Flags:
`--width`, `--height`, `--fps`, `--mode {16x16,8x8}`,
`--ecc {low,medium,high,ultra}`, `--codec {vp9,av1,x264}`, `--bitrate`
(vp9/av1 target, default `3M`), `--crf` (x264 only, default 14), `--force`,
and on decode `--ecc` / `--mode` to force a choice.

For the `8x8` mode, VP9 encoding uses `-tune-content screen -cpu-used 0`,
which keeps the source file small but is fairly slow. The default `16x16`
mode keeps the original faster VP9 settings.

Use a `.webm` output for `--codec vp9` and `.mp4` for `--codec av1` or
`--codec x264`. The decoder handles all of them, and the ECC level is detected
automatically.

## Capacity

### Default: 16x16 tiles, 16 colors

At 1920x1080: 120 x 67 = 8040 tiles/frame, 4020 coded bytes/frame (16
Reed-Solomon blocks of 251-252 bytes).

| ECC | Parity/block (correctable) | Payload/frame | At 30 fps | 1 GiB duration |
|---|---:|---:|---:|---:|
| low | 24 (12) | 3628 B | 106.3 KiB/s | ~2.7 h |
| medium | 36 (18) | 3436 B | 100.7 KiB/s | ~2.9 h |
| **high** (default) | 48 (24) | 3244 B | 95.0 KiB/s | ~3.1 h |
| ultra | 72 (36) | 2860 B | 83.8 KiB/s | ~3.5 h |

At 1280x720: 80 x 45 = 3600 tiles/frame, 1800 coded bytes/frame; with `high`
the payload is 1456 bytes/frame (42.7 KiB/s).

### Dense: 8x8 tiles, 4 colors (`--mode 8x8`)

At 1920x1080: 240 x 135 = 32400 tiles/frame, 8100 coded bytes/frame (32
Reed-Solomon blocks of 253-254 bytes).

| ECC | Parity/block (correctable) | Payload/frame | At 30 fps | 1 GiB duration |
|---|---:|---:|---:|---:|
| low | 24 (12) | 7324 B | 214.6 KiB/s | ~81 min |
| medium | 36 (18) | 6940 B | 203.3 KiB/s | ~86 min |
| **high** (default) | 48 (24) | 6556 B | 192.1 KiB/s | ~91 min |
| ultra | 72-74 (36-37) | 5780 B | 169.3 KiB/s | ~103 min |

At 1280x720: 160 x 90 = 14400 tiles/frame, 3600 coded bytes/frame; with `high`
the payload is 2902 bytes/frame (85.0 KiB/s).

Every frame has a different random-looking tile pattern, and every tile is a
flat block. In the default 16x16 mode the decoder averages the central 8x8
pixels; in 8x8 mode it averages the central 6x6 pixels.

## 8x8 / 4-color experiment results

Measured on a 1 MiB random file at 1920x1080, 30 fps, ECC `high`:

| Build / encoder | Output | Source decode |
|---|---:|---|
| 16x16 / 16 colors, VP9 3M (original defaults) | ~3.6 MiB | OK |
| 16x16 / 16 colors, VP9 2M, screen tune + cpu-used 0 | 2.52 MiB | OK |
| 8x8 / 4 colors, VP9 3M (generic settings) | 3.92 MiB | OK |
| 8x8 / 4 colors, VP9 3M, screen tune + cpu-used 0 | 2.53 MiB | OK |
| 8x8 / 4 colors, VP9 2M, screen tune + cpu-used 0 | 2.49 MiB | OK |
| 8x8 / 4 colors, VP9 1.5M, screen tune + cpu-used 0 | 2.45 MiB | OK |
| 8x8 / 4 colors, second-gen VP9 2M (screen tune) | 2.51 MiB | OK |

Takeaways:

- 4 colors at 8x8 is viable: it has **2x the payload per frame** of the 16x16
  / 16-color build and survives VP9 at 1.5M with ECC `high`.
- The encoder settings matter more than the tile layout: `-tune-content
  screen` and `-cpu-used 0` shrink the output by roughly 30%, but are much
  slower to encode.
- Against an equally tuned 16x16 build it is only ~3% smaller, because the
  4x denser grid needs roughly 2x the video bitrate.
- `-cpu-used 0` is slow (~62 s for this 5.3 s clip); `-cpu-used 2` produced
  3.2 MiB, about halfway between fast and best.

## 16x16 baseline measurements

The following measurements were taken with the original 16x16 / 16-color build.

The encoder pipes raw RGB frames to ffmpeg, so only the ffmpeg codec arguments
change between `x264`, `vp9`, and `av1`. The measurements below are from a 1 MiB
random file (324 frames, 10.8 s, ECC `high`).

**The last column is an extrapolation table for a 1 GiB input file, not a
measurement for small files.** It scales the 1 MiB test results by 1024x (about
3.06 h of video) to estimate the source video size needed for 1 GiB of input.
Real sizes vary with data compressibility and codec overhead; values in that
column are decimal GB.

| Source codec | Achieved bitrate (1 MiB test) | Source file (1 MiB test) | Encode time (1 MiB test) | Extrapolated source for 1 GiB input |
|---|---:|---:|---:|---:|
| x264 CRF 14 | 27.2 Mbps | 35.0 MiB | 11 s | ~37.6 GB |
| **VP9 3M (default)** | 2.78 Mbps | 3.6 MiB | 20 s | **~3.9 GB** |
| AV1 3M | 3.67 Mbps | 4.7 MiB | 17 s | ~5.1 GB |

(1 GiB at ECC `high` is ~3.06 h of video.) Source files themselves decode
byte-exact: VP9 avg 4.1 / max 13 cell errors, AV1 avg 3.6 / max 16.

### Second-generation test (source -> YouTube-like transcode -> decode)

Both source files were re-encoded again with ffmpeg and decoded with `f2v`.
Every line passed byte-exact; "RS max" is the largest number of corrected
symbols in any Reed-Solomon block (correctable = 24 at `high`):

| Source | Second-generation transcode | Cell errors avg / max | RS max | Result |
|---|---|---:|---:|---|
| VP9 3M | x264 8M target (~7 Mbps) | 5.9 / 19 | 4 | OK |
| VP9 3M | VP9 4M target | 16.7 / 34 | 7 | OK |
| VP9 3M | VP9 2M target | 16.7 / 31 | 6 | OK |
| VP9 3M | AV1 3M target | 15.9 / 35 | 8 | OK |
| AV1 3M | x264 8M target | 14.4 / 48 | 8 | OK |
| AV1 3M | VP9 4M target | 18.6 / 54 | 9 | OK |
| AV1 3M | VP9 2M target | 18.3 / 47 | 12 | OK |
| AV1 3M | AV1 3M target | 34.4 / 124 | **21** | OK (tight) |

At 1280x720 (100 KiB file, 71 frames): VP9 source at 2M target (393 KiB) and
its second-generation VP9 1.5M target transcode (1.29 Mbps) both decoded
byte-exact, with max 1 and 5 symbol corrections per block (correctable 21).

**Takeaway:** VP9 at 3M is the default because it is ~10x smaller than x264
CRF 14 while still having large Reed-Solomon margin after a second lossy
generation. AV1 source works too, but AV1 -> AV1 had one frame needing 21 of
24 corrections; use `--bitrate 4M` with `--codec av1` if you want more margin.
H.264 source is still available with `--codec x264`, but at low bitrates it
blurs 16x16 tiles badly; H.264 needs roughly >= 7 Mbps to be safe. For YouTube,
download the VP9/AV1 stream at the original resolution, never a low-bitrate
H.264 stream.

## Source layout (for learning)

| File | Responsibility |
|---|---|
| `src/main.rs` | clap CLI, error printing, `human()` |
| `src/palette.rs` | 16- and 4-color palettes, sampling, nearest-color, k-means fallback |
| `src/layout.rs` | tile modes, `Ecc`, grid geometry, block sizes, stride permutation |
| `src/frame.rs` | 2/4-bit packing, YTF2 header, CRC, Reed-Solomon wrapper |
| `src/ffmpeg.rs` | tool check, ffprobe, decoder child process |
| `src/encode.rs` | hash input, build header, render frames, pipe to ffmpeg |
| `src/decode.rs` | frame loop, auto mode/ECC detection, duplicate/missing frame handling, `.part` + SHA check |

Notes:

- In 16x16 mode (4 bits/tile), each byte holds two symbols: cell `2j` is the
  high nibble and cell `2j+1` is the low nibble. In 8x8 mode (2 bits/tile),
  four cells pack MSB-first into each byte.
- `reed-solomon` uses GF(256) with polynomial `0x11d` and roots `2^0..`; a unit
  test pins a SHA-256 of a known codeword.
- Frames are written to `OUTPUT.part` and only renamed after the SHA-256
  matches; any error removes the partial file and kills ffmpeg.
- The two tile modes are not cross-compatible with each other; the decoder
  auto-detects which mode was used unless `--mode` is given.
