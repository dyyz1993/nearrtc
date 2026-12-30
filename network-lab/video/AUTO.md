# Feedback-driven desktop refinement

[Per-trial results](auto-results.csv) · [Bounded control](ECO.md) ·
[Playback scoring and TailRemote reference](SETTLE.md)

## Results

Mean of four runs per weak-link row and three per recovery row. Rates in
kbps. First text is the left edge score of the first fresh stop picture.
Texture columns measure the previously moving area at 1 s and 5 s.

| Link and sender | Forward | Both | Changed FPS | Within 350 ms | First text | First ms | Texture 1 s | Texture 5 s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Loss, auto | 165.3 | 180.7 | 29.29 | 28.50 | .884 | 185 | .432 | .499 |
| Loss, bounded | 158.4 | 173.4 | 29.21 | 28.50 | .883 | 183 | .371 | .441 |
| Loss, TailRemote | 158.4 | 167.5 | 25.15 | 24.50 | .514 | 271 | .258 | .255 |
| Cuts, auto | 185.5 | 201.1 | 29.00 | 27.00 | .884 | 559 | .438 | .502 |
| Cuts, bounded | 192.5 | 207.4 | 28.22 | 27.57 | .584 | 745 | .270 | .342 |
| Cuts, TailRemote | 182.7 | 192.6 | 24.93 | 22.57 | .506 | 526 | .258 | .255 |
| Recovery, auto | 407.9 | 423.6 | 29.05 | 28.19 | .881 | 184 | .476 | .942 |
| Recovery, continuous | 418.2 | 445.8 | 28.95 | 26.48 | .891 | 191 | .522 | .788 |
| Recovery, bounded | 167.9 | 182.8 | 28.86 | 28.19 | .880 | 192 | .423 | .399 |
| Recovery, TailRemote | 160.2 | 169.2 | 23.43 | 22.57 | .519 | 281 | .256 | .255 |

All eight weak pairs matched both the bounded control and TailRemote on
traffic. All eight cuts used short retransmission. The new stream preserved
more text, with an average 95th percentile motion age of 412 ms on cuts,
up from 327 ms for bounded mode. TailRemote showed a fresh stop picture
33 ms earlier on average. The new sender passed the code threshold in
three of four cut runs and two of four loss-only runs. The previous bounded
sender passed zero and four respectively. No weak sender reached 0.90 on
foliage within five seconds. The new sender reached 0.45 after 1.15 s on
average with cuts. Neither matched control reached that level on cuts.

All three recovery pairs matched the continuous control on traffic.
Only auto reached 0.90 on foliage, in 1850–1922 ms from the stop,
or 1750–1822 ms from the capacity change. Continuous refinement was
faster at first. The recovery streams used substantially more traffic
than the bounded and TailRemote controls. Those comparisons cannot
establish a win at equal cost. None of these sample sizes guarantees
30 changed FPS or statistical significance.

### Repeated bandwidth changes

In [two additional runs](switchback-results.csv), the limit went from
500 kbps to 3 Mbps at 0.35 s, then back to 500 kbps at 2.6 s and up to
3 Mbps again at 5.7 s. A 276 kB allowance for the small-mask code picture
continued sending into the lower limit. Peak age across all presentations
was 1028 and 1020 ms. After capping the small-mask detail stage at 55 kB
or ten submissions, peaks fell to 459 and 405 ms. Timely motion FPS went
from 19.71 and 17.71 to 28.00 in both runs. The two final code scores were
0.975 and 0.980 compared with 0.997 in both earlier runs. Mean bidirectional
traffic decreased from 734 to 526 kbps. These are sender stress tests
using seeds 97 and 98. They are separate from the matched comparisons.
The small-mask high-capacity branch was never entered in the 11 primary
auto traces. Only the two stress cases needed a rerun after that change.

## Enabling it

Update the Rust worker and Python supervisor on both endpoints. In the
[desktop sender example](FOCUS.md#run) use `--desktop-i420 --desktop-auto`.
Omit `--desktop-kbps`. This opt-in policy is for 30 Hz 3840×2160 I420
capture and 1920×1080 playback on one path. It keeps a single libx264 Main
encoder, the motion prefilter and a long GOP. Existing modes are unchanged.
An open but quiet capture pipe continues to drive refinement. EOF terminates
the stream. The encoder needs a PyAV build with writable codec rate and VBV
fields. The experiment used PyAV 19.1.0.

## Sender and receiver

* Start at 265 video kbps. Retain unfiltered pixels outside the motion mask.
  An actual input change always preempts a pending idle picture. The output
  codec receives whole pictures. The decoder never has to interpret a
  partially transmitted access unit or a tile map.
* Use arrival spacing within a train of media fragments to estimate capacity.
  Drop measurements with less than 1800 subsequent bytes or a duration below
  1 ms. A report without new received bytes cannot indicate recovery. Two
  high samples at or above 1500 kbps open the larger budget. One sample below
  1050 kbps, a delay increase above 160 ms during motion, stale observations
  or a counter reset withdraw it. During recovered motion the nominal video
  rate uses 45% of the estimate, up to 4500 kbps. The estimator does not see
  the simulated link schedule, pixel scores or source scene labels.
* On the first quiet tick send the unfiltered input. Leave time to detect
  lost references. If 32% or less of the image was moving, spend up to 12
  submissions on the stop including the first. Otherwise use up to seven,
  allowing more bits per picture for texture. Pace further submissions using
  real encoded sizes, an allowance for headers and redundancy, and the
  current delivery estimate. The pacer permits 80 ms of scheduling credit.
  The weak limits on additional encoded data are 20 or 28 kB. With sustained
  headroom the policy allows up to 48 pictures or 276 kB of additional
  video for a large mask and 10 pictures or 55 kB for a small mask. These are soft budgets checked before encoding the next picture.
  Encoder rate settings are distinct from actual wire rates.
* No new source pixels are required to switch during the burst. When the
  budget is exhausted and there is no media to measure, an improvement may
  remain invisible until new capture or the ten-second maintenance refresh.
  The controller cannot observe the receiver's actual SSIM in normal use.
  A slower link than the initial budget can cause queue growth and stalls.
* Bit 3 in the encrypted frame flags opts the managed viewer into extended
  reports. The local control pipe reserves bit 31 of the hold indication
  for this option. The authenticated feedback message appends a four-byte
  big-endian kbps estimate to the 16-byte report. An extended gap request
  gives the next expected complete frame ID. Old senders still receive
  16-byte reports. There is no version negotiation for the new mode.
  If the initial keyframe was lost before the viewer saw any media, empty
  authenticated reports after 800 ms trigger a refresh at most once per
  second until the first media acknowledgment. This avoids a startup
  deadlock when capture supplies only one still picture.
* The single-path sender keeps at most four access units and 24 KiB of
  encrypted fragment bodies including parity. A short end-of-burst gap
  can request a contiguous suffix once. Packets go out with fresh path
  sequence numbers. A repeated gap during the next 550 ms allows time for
  delivery. An uncached gap, persistent failure, explicit reference loss,
  migration or restart can still request a keyframe. Retransmissions count
  toward both the forward and bidirectional budgets.

## Experiment

Use the [same capture and playback harness](SETTLE.md#experiment) with the
[previous traffic accounting](ECO.md#comparing-actual-traffic). The nominal
RTT is 240.7 ms with 1% forward loss after 350 ms. In the handoff profile
two 120 ms blackouts straddle the final frame of each movement. The recovery
profile changes the limit from 500 kbps to 3 Mbps at 6.1 s, 100 ms after
the second stop. The 11 s runs include 3.5 s of motion. Both forward and
bidirectional bit counts must be within 10% of a reference in each pair.
This test compares measured traffic and never pads a stream to pass.

For the two constant-capacity profiles, the controls are the saved
`eco`, `lean` and `tail` runs from the previous study, seeds 91, 92, 95
and 96. All four modes ran serially for recovery seeds 91–93 with the order
reversed on even rounds. A pilot and one earlier tuning pass were kept
separate. Only the final policy is scored. These are short, simulated,
single-host Linux runs using a real software codec, UDP, local coturn and
Chromium. No macOS hardware encoder or cross-machine measurements are
included. The TailRemote comparison uses its Linux encoder and real
transport plus the lab reproduction of the six-repeat capture schedule.
Its encoder starts with the same nominal setting as the prior comparison,
including on the rising link.

Changed FPS excludes idle submissions and requires 574 changed right-panel
samples. Timely FPS also requires a frame age no greater than 350 ms. First
text and delay use the earliest presented frame with a source ID at or
after each stop and average both stops. The delay starts at the source
stop, 70 ms before the end of each blackout. A previously frozen picture
cannot pass. Text is measured on static left-panel edge patches. The
optional English OCR error at slot 312 samples the second movement after
the first stop. Neither statistic guarantees all scripts are readable.
The right panel must maintain 0.90 SSIM for 200 ms to pass. At slot 312 after cuts, the four English samples averaged 0.36%
character error for auto, 0.72% for bounded and 49.46% for TailRemote.
The 0.40,
0.45 and 0.50 thresholds are only intermediate progress measures.

## Reproduction

With the [desktop prerequisites](FOCUS.md) and pinned TailRemote checkout,
use a new output directory. The commands rerun even the historical controls.

```bash
cargo build --release --locked --manifest-path crates/Cargo.toml --bin neartc-video
cd network-lab/video
dest="$work/auto"
for start in 1 5; do
  python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/trials" \
    --rates 500 --start "$start" --rounds 2 --modes auto eco lean tail --networks random handoff
done
python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/trials" \
  --rates 500 --start 1 --rounds 3 --modes auto eco lean tail --networks recovery
python -B score_auto.py "$dest/trials" --csv "$dest/results.csv" --ocr
python -B auto_report.py "$dest/trials" "$dest/report.html"
python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/switch" \
  --rates 500 --start 7 --rounds 2 --modes auto --networks switchback
python -B -m unittest discover
python -B check_desktop.py
python -B check_restarts.py
```

The offline HTML uses seed 91 for its full-resolution examples. Text
examples and TailRemote stills are browser PNGs. NearRTC stills are FFmpeg
decodes from the ordered received H.264 stream at the last frame ID
presented within the trial. Presentation scores always come from Chromium.
