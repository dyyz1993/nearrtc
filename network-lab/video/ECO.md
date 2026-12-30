# Bounded desktop refinement at 500 kbps

[Raw scores](eco-results.csv) · [Earlier low-rate mode](LEAN.md) · [Test definitions](SETTLE.md)

## Measurements

Each row averages four trials. Text is the mean of each trial's median
left-panel SSIM. Delay averages the four motion-frame medians. The OCR
column averages eight English samples per row. Lower error is better.

| Condition and mode | Forward kbps | Both directions kbps | Changed FPS | Text | OCR error | Delay ms |
|---|---:|---:|---:|---:|---:|---:|
| Random, bounded | 158.4 | 173.4 | 29.21 | 0.860 | 0.68% | 181 |
| Random, previous | 419.4 | 447.4 | 29.36 | 0.856 | 0.68% | 188 |
| Random, TailRemote | 158.4 | 167.5 | 25.15 | 0.508 | 56.90% | 258 |
| Cuts, bounded | 192.5 | 207.4 | 28.22 | 0.782 | 1.17% | 181 |
| Cuts, previous | 425.1 | 452.6 | 27.50 | 0.893 | 0.45% | 186 |
| Cuts, TailRemote | 182.7 | 192.6 | 24.93 | 0.510 | 51.31% | 268 |

All eight pairs passed the traffic test. The new configuration led the
six-repeat reference on changed FPS in each. Under random loss, the old
419.4 kbps forward rate included 170.0 kbps of idle video, 83.2 kbps of
active video, 76.7 kbps of data headers and 89.5 kbps of repair packets.
The new contributions were 30.3, 65.9, 27.3 and 34.9 respectively.
The number of idle pictures dropped from 223 to 20 in each random trial.

Text did lose quality after cuts. The bounded sender reached the code
threshold in 893–1063 ms with random loss and missed after cuts. The
six-repeat reference missed in both cases. No configuration reached
the foliage threshold within five seconds. Under random loss the final
foliage score fell from 0.784 to 0.441 versus 0.255 for the reference.
With cuts the corresponding scores were 0.682, 0.342 and 0.255.
The earlier high-traffic mode remains useful for still-picture quality.

One previous-mode random trial at seed 96 missed the required last
foliage input frame. The scorer rejected it. The archive retains the
invalid trace separately and the results use a rerun of that mode with
the same seed. Other modes in the pair were unchanged.

## Using the sender

Build the updated Rust worker and Python supervisor on **both endpoints**.
In the [desktop example](FOCUS.md#run) use
`--desktop-i420 --desktop-eco --desktop-kbps 265`. This enables the
low-rate Main profile, single H.264 stream, balanced repair, long GOP,
motion filter and bounded refinement. No tile or receiver postfilter is
needed. The viewer must understand the new application flags. There is no
version negotiation. Earlier senders remain compatible with the new viewer.
All new behavior is opt-in. These fixed-rate trials do not validate the
existing feedback ladder, hardware codecs, macOS, or long mobile sessions.

## Why the traffic changed

The previous `lean` sender re-encoded the held screen on every 30 Hz tick
for five seconds and then kept sending at 10 Hz. Each fill also carried
repair fragments and packet headers. Simply stopping fills triggered the
120 ms media-gap watchdog and more keyframes.

* The sender submits a clean picture on the first quiet tick. It allows
  half a second for loss feedback, then submits up to nine more clean
  pictures. A real input change cancels the pause immediately. After a
  refresh request the sender can send 16 pictures including the IDR.
  Duplicate requests within 500 ms of a subsequent keyframe are coalesced.
  The normal 120-picture GOP counts encoded pictures instead of wall time.
  A ten-second pause triggers an eight-picture maintenance burst.
* In the encrypted frame flags, bit 0 denotes a keyframe, bit 1 an
  intentional hold and bit 2 the bounded mode. The viewer notifies its
  local worker of a hold only after authentication, frame-order checks and
  delivery to the consumer. A newer fragment invalidates it. A missing
  end marker therefore does not permanently disable recovery. The receiver
  expires a hold after 12 s without media. If every packet of a very short
  update vanishes during an existing hold, a stale picture may persist
  until new input or the maintenance burst.
* Feedback continues on a 60 ms timer instead of 25 ms. This leaves time
  for normal round-trip variation, though stalls can still trigger a keyframe.
  The 500 kbps link uses 265 kbps nominal video, x264 veryfast and a
  0.8-second VBV. The earlier version uses 300 kbps, superfast and a
  half-second VBV. The same balanced repair scheme operates on both.
  Fewer packets mean fewer repair bytes.

## Comparing actual traffic

Use the [same experiment](SETTLE.md#experiment) with 240.7 ms base RTT,
1% forward packet loss and optional 120 ms cuts across both stops.
All video starts from the same 4K fixture. Both receivers display 1080p.
The TailRemote comparison runs its Linux software encoder, native TailRTC
and browser viewer with the six-repeat capture schedule reproduced in the
lab. Each trial contains 3.5 s of motion and 7.5 s of stillness. Savings
will differ for continuous scrolling or full-screen video.

The fit criterion uses *both* forward bits and forward-plus-reverse bits.
Both must be within 10% of the TailRemote trace in that pair. Use integer
counts before rounding. Keep failures and outliers. The shaping rate is the
same for both peers. The actual rates are outcomes, not imposed by padding.
Testing uses the previous random seeds 91 and 92 and two new seeds 95 and
96. For 91 and 92 only the bounded sender was rerun. The reference files
come from the preceding experiment. All three configurations were rerun
serially in both orders for the new seeds. Do not infer statistical
significance from these short trials.

The forward and reverse columns use the modeled bottleneck including
IPv4/UDP overhead and dropped packets. Setup and drain traffic count in
the numerator, as in the earlier runs. Divide by 11 seconds throughout.
The local directory, separate signaling and local TURN adapter are outside
this measurement. Active and idle video columns are contributions to the
whole-run mean. The residual includes framing and repair. TailRemote's
encoded sizes cannot identify wire-level repair traffic separately.
For new NearRTC traces the link counts protected data and parity datagrams
separately. The scorer cross-checks the counts against the fragment layout
and includes parity headers in repair_wire. The earlier NearRTC split uses
the same deterministic layout and the remainder of the recorded forward
traffic on its single active path.

Text SSIM uses edge patches in the left panel during motion.
The supplementary CER is Tesseract's English character error rate in
percent on the two moving-scene PNG snapshots, slots 72 and 312. Lower
is better. Blank means the in-motion shot was unavailable. It does not
describe Chinese legibility or every displayed frame. Higher changed FPS
can coexist with lower fine detail. Recovery still requires luma SSIM
of 0.90 for 200 ms in the previously moving region.

## Reproduction

Use the same dependencies, fonts, coturn, pinned checkout and prepared 4K
fixture as [the original desktop benchmark](FOCUS.md). From the repository
root with the video environment active and a new output folder:

```bash
cargo build --release --locked --manifest-path crates/Cargo.toml --bin neartc-video
cd network-lab/video
dest="$work/eco"
for start in 1 5; do
  python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/matched" --rates 500 --rounds 2 --start "$start" --modes eco tail lean
done
python -B score_eco.py "$dest/matched" --ocr --csv "$dest/results.csv"
python -B settle_report.py "$dest/matched" "$dest/report.html"
python -B -m unittest discover
python -B check_desktop.py
```
