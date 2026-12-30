# 1440p60 video lab

See [newest-frame presentation](LATEST.md) for the opt-in Latest sender,
staggered repair and measured delay after decoding.

See [continuous motion through blackouts](REPLAY.md) for the opt-in
desktop sender, bounded fragment retransmission and measured recovery
against TailRemote with matched traffic.

See [low-latency recovery and sustained weak links](QUICK.md) for the opt-in
sender, matched TailRemote runs and continuous-motion stress cases.

See [automatic weak-link refinement](AUTO.md) for the 1080p30 desktop sender,
frame repair and recovery comparisons after brief blackouts.

See [single-stream 4K input and static text](FOCUS.md) for motion-only pixelation,
a 1080p floor and browser screenshot measurements.

See [motion, loss recovery and adaptive encoding](MOTION.md) for the latest
1440p60 comparison and the measured limits of the 15 FPS target.

See [QHD recovery and bandwidth](QHD.md) for the shared-encode comparison
over matched TURN/TCP paths and [restart supervisors](RESUMPTION.md) for
the independent address directory and command-line streaming example.

See [roaming and outages](ROAMING.md) for a separate live 360p30 Chromium
test of reconnection, UDP rebinding and IP changes in both directions.

See [EU240 replay and loss tests](EU240.md) for the published recording
check and the separate 32 s HEVC simulation at 240.7 ms RTT.

Two separate experiments run on Linux without hardware codecs. One isolates
the bandwidth controllers in a simulated FIFO. The other runs NearRTC over
actual loopback UDP and records a private X11 viewer. Neither measures two
full remote desktop applications against each other.

## Paired replay

[Results CSV](results.csv) for one 22 s cycle of the upstream workload.
Each cell lists TailRemote's TailRTC estimator first, then NearRTC.

| Link Mbps | H.264 target Mbps | Delivered FPS | Drop % | P95 frame age ms | Source SSIM |
|---|---|---|---|---|---|
| 16 | 12 | 58.82 / 59.27 | 2.35 / 1.59 | 368 / 185 | .920 / .920 |
| 25 | 12 | 59.27 / 59.77 | 1.59 / .76 | 368 / 168 | .920 / .920 |
| 18 → 8 → 18 | 12 | 53.34 / 53.80 | 11.45 / 10.69 | 2001 / 1935 | .920 / .920 |
| 18 → 8 → 18 | 12 or 6 | 56.26 / 57.36 | 6.60 / 4.78 | 601 / 451 | .901 / .893 |

All eight recordings have 1,320 ticks, five initial blank frames and zero
freezes over 200 ms. The upstream analyzer scores the 1,315 readable ticks.
In the fixed-rate dip, interval P99 worsened from 34 to 37.68 ms.
A separate timing-only control with the 6 Mbps encode displayed all 1,320
frames on both sides in all three profiles. Results depend on the workload,
initial rate and display buffer. Deterministic repeats check reproducibility
and supply no independent evidence of statistical significance.

* Playwright advances the original benchmark canvas and CRC barcode at 60 Hz.
  The input is pre-rendered, so host capture and browser scheduling cost are excluded.
* The [reference adapter](../../docs/RATE_CONTROL.md) builds the pinned C estimator.
  Both controllers start at the same RTT-based rate. The harness feeds each
  its own delivery observations every 50 ms, as TWCC or window summaries.
  The shared pacer caps bursts at 1.5 times the target, up to 25 Mbps.
* Simulated one-way delay is 120 ms each way. The forward FIFO serves
  H.264 payloads in chunks up to 1,200 bytes. Capacity changes at 7 and 14 s.
  No loss, cross traffic, wire overhead, finite buffer or retransmission is modeled.
* The fixed test uses identical bytes. Optional fallback selects the lower
  encode at aligned one-second IDRs if a feedback window in the preceding
  three seconds showed over 25 ms minimum excess transit. This shared lab
  rule used 8 s at 6 Mbps for TailRTC and 9 s for NearRTC during the dip.
  Source SSIM averages FFmpeg All scores for the selected encodes by source
  frame, before display skips or recording. It excludes temporal quality.
* Actual H.264 frames are decoded and re-recorded at fixed display ticks.
  Decode, encode and render costs are excluded from the simulated clock.
  The viewer shows the newest complete due frame, holding or skipping as needed.
  Age is the display tick minus that frame's source timestamp, including the
  168 ms playout offset and excluding blanks. Input-to-photon latency is unmeasured.
* The upstream analyzer reads the recording pixels. The scorer checks frame
  counts against the trace. Our provisional screen requires NearRTC to exceed
  baseline FPS, reduce drops, avoid worse P95 age and reach ≥58 FPS, ≤3% drops,
  ≤20 ms P95 intervals, ≤220 ms P95 age and zero freezes. Exit 1 indicates a
  failed screen. Both dip tests fail. Check quality and repeated live tests
  independently before allocating machines.

## Reproduce from the repository root

Use trusted checkouts, Python 3.12, Rust stable, a C compiler, Chromium on PATH,
FFmpeg with libx264, ffprobe and at least 10 GB of free scratch space.

```bash
lab="$PWD/network-lab/video"
work=$(mktemp -d)
python3 -m venv "$work/env"
source "$work/env/bin/activate"
pip install -r "$lab/requirements.txt"
git clone https://github.com/lewisorton/tailremote.git "$work/tail"
git -C "$work/tail" switch --detach aeb64bb4d9c464598ba08d858b5579ca5a609117
git clone https://github.com/LewisOrton/remote-desktop-benchmark.git "$work/bench"
git -C "$work/bench" switch --detach b6200eeb2aa10ffc5d8b37a529b6a8e7a0971fdd
python -B "$lab/test_video.py"
python -B "$lab/source.py" "$work/bench" "$work/in.yuv" --width 2560 --height 1440
encode_clip() {
  ffmpeg -nostdin -n -loglevel error -s 2560x1440 -pix_fmt yuv420p -r 60 -f rawvideo \
    -i "$work/in.yuv" -c:v libx264 -tune zerolatency -preset ultrafast -threads 3 \
    -b:v "$1" -maxrate "$1" -bufsize "$2" -g 60 -sc_threshold 0 "$work/$3.mkv"
  ffmpeg -nostdin -loglevel error -s 2560x1440 -pix_fmt yuv420p -r 60 -f rawvideo \
    -i "$work/in.yuv" -i "$work/$3.mkv" -filter_complex \
    "[0:v]settb=1/60,setpts=N[r];[1:v]settb=1/60,setpts=N[d];[r][d]ssim=stats_file=$work/$3.ssim" -f null -
}
encode_clip 12M 1200k high
encode_clip 6M 300k low
python -B "$lab/replay.py" "$work/tail" "$work/high.mkv" "$work/fixed" --render steady dip roomy
python -B "$lab/replay.py" "$work/tail" "$work/high.mkv" "$work/adaptive" \
  --fallback "$work/low.mkv" --render dip
python -B "$lab/score.py" "$work/bench" "$work/fixed" --ssim "$work/high.ssim" "$work/low.ssim"
python -B "$lab/score.py" "$work/bench" "$work/adaptive" --cases dip --ssim "$work/high.ssim" "$work/low.ssim"
```

## Real sockets and software codecs

Use a dedicated empty 2560×1440 X11 display with its own access control.
The recorder captures that region of the display, including any other windows.
Run from the same shell after preparing the input above. Substitute the
dedicated display number and set XAUTHORITY for that server.

```bash
cargo build --release --locked --manifest-path crates/Cargo.toml --bin neartc-video
python -B "$lab/loopback.py" "$work/in.yuv" "$work/viewer.mkv" --display :97 \
  --width 2560 --height 1440 --mbps 18 --delay-ms 120 --outage --buffer-ms 48
(cd "$work/bench" && python -B -m rd_bench analyze "$work/viewer.mkv" \
  --source-fps 60 --network local-outage --tool NearRTC --out "$work/viewer.json")
```

Each loopback proxy adds 120 ms one way. The first discards traffic from
8 to 10 s after proxy startup. Both share one kernel and CPU. Mirror mode
duplicates all fragments across paths, roughly doubling traffic. Stripe mode
splits packets without repair. Reassembly tolerates four frames in flight,
discards duplicates and skips expired holes. After a gap, decoding resumes at
a keyframe. The live sender uses fixed-rate x264 and the Rust mode scheduler.
The replay feedback controller and fallback logic are separate from this sender.

| Trial | Path 1 discarded packets | Reassembled | Viewer flips | Delivered FPS | Drop % | Interval P95 ms |
|---|---:|---:|---:|---:|---:|---:|
| 1 | 3326 | 1320 | 1313 | 58.86 | 1.90 | 17 |
| 2 | 3045 | 1320 | 1319 | 38.03 | 9.86 | 50 |
| 3 | 3444 | 1320 | 1313 | 51.10 | 14.78 | 34 |

All three recordings had zero freezes over 200 ms. Encoding 22 s of content
took 22.10, 31.65 and 22.24 s respectively while sharing the machine with
decoding and recording. Distinguish receipt, display flips and captured frames.

### Separate hosts (untested)

A scripted two-host round over `resumption.py` (directory, viewer, sender,
arrival timestamps per chunk) is in [multihost/](multihost/README.md); the first
measured run and its limits are in [docs/VIDEO_ROUND1_ZH.md](../../docs/VIDEO_ROUND1_ZH.md).

Use an isolated trusted lab. Give each endpoint the same fresh 32-byte random
hex-encoded secret in NEARRTC_VIDEO_KEY via a secret manager for one run.
The Python endpoints authenticate each frame with AES-GCM and its frame ID.
The Rust transport authenticates each datagram. Update both ends together.
There is no signaling, NAT traversal, key exchange or peer discovery. Use
numeric peer addresses. Bind locally to `0.0.0.0:PORT` or `[::]:PORT` to
allow source selection by the OS across routes in the same address family.
Binding a specific local IP pins that endpoint. Two port pairs on one route share its
bottleneck. Verify routing separately. Start the receiver first.

```bash
# On B with an SDL display
python -B "$lab/video.py" recv --width 2560 --height 1440 --buffer-ms 48 \
  --path "$B1:46501" "$A1:46500" --path "$B2:46503" "$A2:46502"
# On A with the source clip
python -B "$lab/video.py" send --width 2560 --height 1440 --input "$work/in.yuv" \
  --mode mirror --mbps 18 --path "$A1:46500" "$B1:46501" --path "$A2:46502" "$B2:46503"
```
