# Single-stream desktop text and motion

[Automatic switching and gap repair](AUTO.md) ·
[Traffic-matched comparison](ECO.md) ·
[Idle refinement and loss](SETTLE.md) ·
[Standard runs](focus-results.csv) · [Long GOP](focus-long-results.csv) ·
[Previous 1440p experiments](MOTION.md)

## Pipeline

The opt-in desktop sender consumes 3840×2160 I420 at 30 Hz. Feedback
selects the video rate using the existing delivery estimator. This mode
ignores the old ladder's spatial sizes and frame rates. At 12 Mbps or
higher the output is UHD, from 6 Mbps it is 1440p and below 6 Mbps it is
1080p. Changing rate starts a new encoder with a keyframe. There is no
sub-1080p fallback. A starved link can still stall or get behind.

Before encoding, the CPU filter compares successive unfiltered source
frames at the chosen output size. It computes mean absolute change per
8×8 area on all three planes. A difference of at least four levels on any
plane activates the mask for four input frames. Active pixels take the
average color of a square on a coarser grid. The side length is 8, 16,
32, 64 or 96 pixels depending on the video budget. A completely static
input automatically returns to the unfiltered version. Stationary pixels
outside the mask pass through unchanged at the preprocessor. Edges of
small moving objects can affect nearby pixels in the same detection cell.

One ordinary H.264 stream carries the whole desktop. No tile coding, extra
layer or modified decoder is required. Full-frame scaling, quantization and
keyframe refresh can still degrade static text. With full-screen motion the
filter can affect most of the screen. The current implementation uses
OpenCV and libx264 on Linux. No Metal or VideoToolbox measurements.

## Run

Use the [supervised streaming setup](RESUMPTION.md#run) with its private
directory and viewer. For a paced 4K input replace only the sender.

```bash
ffmpeg -re -i clip.mp4 -vf scale=3840:2160,fps=30 -an -pix_fmt yuv420p -f rawvideo - |
  python -B network-lab/video/resumption.py sender 10.0.0.9:45780 --local 0.0.0.0:45782 --desktop-i420
```

Optional `--desktop-kbps 750` pins the video budget for a fixed link.
`--desktop-long-gop` changes periodic IDR spacing from 1 to 4 seconds
and VBV size from 1/6 to 1/3 of a second of video. Both modes support
on-demand refresh. Longer GOPs can slow recovery from loss. Neither
mode promises a minimum display cadence.

## Experiment

Follow the [video setup](README.md#reproduce-from-the-repository-root)
through creation of `in.yuv`. Install coturn as for [QHD](QHD.md),
Tesseract 5 with English trained data, Noto Sans CJK and DejaVu Sans Mono.
Run from the repository root in the activated video environment.

```bash
bash network-lab/video/run_focus.sh "$work" "$work/focus"
python -B network-lab/video/check_desktop.py
```

* Chromium renders a static editor and English calibration lines at 2×
  device scale. A 2048×1792 motion window uses a crop of the pinned
  rd-bench source. The eight seconds include two seconds of scrolling,
  4.8 seconds of moving foliage, then about 1.2 seconds still. The input
  is shared by both encoders. Each series alternates which runs first.
* Fixed links use 75% of capacity as the nominal video budget on both
  sides. This isolates preprocessing from bandwidth estimation. Both
  variants take the same 4K input and scale to 1080p. They use matching
  x264 baseline ultrafast, zero-latency and buffer settings with no B
  frames. The control only lowers the bitrate. The treatment additionally
  pixelates changed regions. Both are real-time encodes. This experiment
  does not compare the adaptive ladders or the TailRemote stack.
* The [QHD harness](qhd.py) runs the Rust UDP workers, local TURN/TCP
  hop and Chromium WebCodecs decoder with 120.35 ms modeled one way,
  a four-core CPU quota and no injected loss. The source skips ticks
  more than 33 ms behind. The timed loop excludes fixture generation.
  This is one machine. The raw traces use the desktop field for these
  live encodes. The live flag identifies the separate 1440p encoder.
* CRC-verified unique IDs visible in browser callbacks divided by 8 give
  the reported FPS. The 36-cell barcode is added after the filter. The
  first callback can be unreadable. At low rates compression can also
  spoil a barcode, so compare callbacks and received counts. Full seconds
  count seven non-overlapping display bins after first presentation.
  Motion FPS counts changes in the right window from 0.5 to 6.8 s with
  at least 1% of luma samples changing by four or more. This is a proxy
  for movement, including potential compression artifacts.
* PNGs are drawn at 1920×1080 from cloned Chromium video frames held at
  the first readable ID within 0.5 s of 1.5, 4.5 and 7.7 seconds. The
  report shows the actual source time and allows native PNG download.
  Tesseract reads the same six English and numeric lines from each PNG,
  converting whitespace runs to one space. Character error rate is edit
  distance divided by reference length. The uncompressed reference has
  zero OCR errors. The OCR score excludes Chinese and source code.
* Text SSIM compares received H.264 decoded luma to the 1080p reference.
  The crop spans x=56…599 and y=136…863. Only 8×8 windows with reference
  range of at least 24 contribute so white margins do not dominate.
  The CSV reports all received frames and a second series restricted to
  CRC-confirmed IDs. These metrics do not measure full-screen fidelity.
  Age includes processing, transmission and presentation since the
  scheduled input tick. It excludes physical scanout and user input.

## Results

Each pair lists direct rate reduction first and motion pixelation second.
Standard rows use medians of three runs. Long rows use the midpoint of
two runs. CER here uses the 4.5 s moving foliage screenshot only.

| Link Mbps | GOP | Verified FPS | Motion FPS | Received text SSIM | English CER % | P95 age ms |
|---|---|---:|---:|---:|---:|---:|
| 0.5 | 1 s | 26.13 / 28.25 | 25.56 / 23.97 | .301 / .431 | 74.37 / 66.43 | 242 / 275 |
| 1 | 1 s | 29.63 / 29.88 | 29.68 / 29.52 | .567 / .803 | 49.82 / 0 | 251 / 252 |
| 2 | 1 s | 29.88 / 29.63 | 30 / 29.84 | .773 / .901 | 0 / 0 | 220 / 243 |
| 4 | 1 s | 29.38 / 29.63 | 29.37 / 29.52 | .890 / .940 | 0 / 0 | 240 / 231 |
| 0.5 | 4 s | 29.31 / 29.75 | 29.37 / 27.86 | .551 / .830 | 60.47 / 2.35 | 288 / 302 |
| 1 | 4 s | 29.88 / 29.81 | 29.52 / 29.92 | .692 / .917 | 41.70 / 0 | 282 / 297 |

At 1 Mbps the standard filter reached at least 30 IDs in 20 of 21
display seconds. At 0.5 Mbps the long preset improved text but the moving
window changed less often and the longest verified gap reached 249 ms.
At that rate the standard preset had a median 13 unread callbacks with
the filter and 31 without. Low-rate FPS is a conservative count. At 2
and 4 Mbps the direct control already rendered the English lines well at
4.5 s. The 1.5 s scroll scene at 2 Mbps still favored the filter (26.35%
versus 0% CER). The filter trades substantial moving detail for these
gains. It cannot guarantee a readable moving window or uniformly smooth
playback. The long preset remains optional pending loss and refresh tests.

In the downloaded archive open index.html for all rounds or run
`python -B score_focus.py trials` and `python -B score_focus.py long` with
the supplied 1080p luma references to recompute the two CSV files.

## TailRemote encoder and browser control

[Readability CSV](tail-readability.csv) uses the same source and two
runs at each of 500 and 1000 kbps. To reproduce after the above test
with the pinned TailRemote tree and a system libx264 shared library, run

```bash
cd network-lab/video
python -B focus_bench.py "$work/tail" "$work/focus/desk.i420" "$work/tail-focus/tests" \
  --tail-encoder --rounds 2 --rates 1000 500
python -B tail_readability.py "$work/focus" "$work/tail-focus"
```

Open `blind.html` in the second output directory. The labels are hidden
initially. Try reading small text and inspecting the moving window before
revealing the identities. No human preference study has been conducted.

The tail arm calls Linux tr_sw_create and tr_sw_encode with NV12 through
the external checkout's unmodified H.264 fallback. The filtered arm adds
the NearRTC prefilter before the very same encoder. Both use upstream
TailRTC and the web session. The lab supplies source frames, signaling,
fixed encoder targets and the local TURN hop. It does not exercise
native capture, ongoing bandwidth feedback to the encoder, additional
keyframe requests, or platform-specific post-stop timers. The encoder
uses infinite keyint and its own VBV. Saved .tx.h264 files are at sender
output. All reported visual scores are computed on browser PNGs.

The near and long arms reuse the corresponding first two runs of the
earlier NearRTC standard and 4 s trials. Their encoders, buffering and
transport differ from the tail arm. Compare tail vs filtered to isolate
the effect of the prefilter. Actual transmitted loads vary even with equal
targets. Each screenshot's crop is compared to its own source timestamp,
using grayscale PNGs and expanded reference luma. Scores differ from
the whole-run decoded luma scores above. ID values use 60 Hz units.
