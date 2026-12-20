# f2v (Rust)

Rust port of [`../f2v.py`](../f2v.py): store any file inside a video as a grid
of **16 colors = 4 bits per tile**, protected by Reed-Solomon, per-frame CRC32,
frame sequence numbers and a whole-file SHA-256, so YouTube's lossy re-encoding
can be corrected.

The intentional difference from the Python version is the tile size:
**16x16 pixels** instead of 48x48.

## Build & run

```bash
cd f2v-rs
cargo build --release
cargo test

# encode a file (defaults: 1920x1080, 30 fps, ecc=high, codec=vp9, bitrate=3M)
./target/release/f2v encode FILE out.webm

# decode a video (ECC auto-detected)
./target/release/f2v decode out.webm FILE
```

Requires `ffmpeg` and `ffprobe` on `PATH`. Flags:
`--width`, `--height`, `--fps`, `--ecc {low,medium,high,ultra}`,
`--codec {vp9,av1,x264}`, `--bitrate` (vp9/av1 target, default `3M`),
`--crf` (x264 only, default 14), `--force`, and `--ecc` on decode to force a
level.

Use a `.webm` output for `--codec vp9` and `.mp4` for `--codec av1` or
`--codec x264`. The decoder handles all of them, and the ECC level is detected
automatically.

## Capacity

At 1920x1080 with 16px tiles: 120 x 67 = 8040 tiles/frame, 4020 coded
bytes/frame (16 Reed-Solomon blocks of 251-252 bytes).

| ECC | Parity/block (correctable) | Payload/frame | At 30 fps | 1 GiB duration |
|---|---:|---:|---:|---:|
| low | 24 (12) | 3628 B | 106.3 KiB/s | ~2.7 h |
| medium | 36 (18) | 3436 B | 100.7 KiB/s | ~2.9 h |
| **high** (default) | 48 (24) | 3244 B | 95.0 KiB/s | ~3.1 h |
| ultra | 72 (36) | 2860 B | 83.8 KiB/s | ~3.5 h |

At 1280x720: 80 x 45 = 3600 tiles/frame, 1800 coded bytes/frame; with `high`
the payload is 1456 bytes/frame (42.7 KiB/s).

Every frame has a different random-looking tile pattern, but each tile is a
flat 16x16 block; the decoder averages the central 8x8 pixels.

## Source video size and transcode robustness

The encoder pipes raw RGB frames to ffmpeg, so only the ffmpeg codec arguments
change between `x264`, `vp9`, and `av1`. Measured on a 1 MiB random file
(324 frames, 10.8 s, ECC `high`):

| Source codec | Achieved bitrate | Source file | Encode time | 1 GiB input source |
|---|---:|---:|---:|---:|
| x264 CRF 14 | 27.2 Mbps | 35.0 MiB | 11 s | ~37.5 GB |
| **VP9 3M (default)** | 2.78 Mbps | 3.6 MiB | 20 s | **~3.7 GB** |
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

| File | Responsibility | Python counterpart |
|---|---|---|
| `src/main.rs` | clap CLI, error printing, `human()` | `main()`, `human()` |
| `src/palette.rs` | 16-color palette, sampling, nearest-color, k-means fallback | `PALETTE_*`, `sample_cell_colors`, `classify_*` |
| `src/layout.rs` | `Ecc`, grid geometry, block sizes, stride permutation | `Layout`, `make_layout`, `_stride_for` |
| `src/frame.rs` | nibble packing, YTF2 header, CRC, Reed-Solomon wrapper | `bytes_to_symbols`, `symbols_to_bytes`, `encode_frame_data`, `attempt_decode` |
| `src/ffmpeg.rs` | tool check, ffprobe, decoder child process | `require_tools`, `probe_video`, `decoder_cmd` |
| `src/encode.rs` | hash input, build header, render frames, pipe to ffmpeg | `cmd_encode`, `render_frame` |
| `src/decode.rs` | frame loop, auto ECC, duplicate/missing frame handling, `.part` + SHA check | `cmd_decode`, `decode_stream` |

Notes on the port:

- With 4 bits/tile, the Python bit-array packing is exactly nibble packing:
  cell `2j` = high nibble of byte `j`, cell `2j+1` = low nibble.
- `reed-solomon` 0.2.1 uses the same GF(256) parameters as `reedsolo`
  (poly `0x11d`, roots `2^0..`), so codewords are byte-identical. A unit test
  pins a SHA-256 of a known codeword.
- Frames are written to `OUTPUT.part` and only renamed after the SHA-256
  matches; any error removes the partial file and kills ffmpeg.
- Because the Rust build uses 16px tiles and `f2v.py` uses 48px tiles, videos
  are not cross-compatible between the two implementations.
