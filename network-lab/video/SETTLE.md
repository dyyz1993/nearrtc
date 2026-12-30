# Motion, idle refinement and loss

[500 kbps follow-up](LEAN.md) ·
[Per-trial data](settle-results.csv) · [Desktop setup](FOCUS.md) · [Scorer](score_settle.py)

## Observed results

The main comparison contains nine pairs. Values below are ranges across
the trials. Each FPS cell gives motion IDs displayed per second followed by
the subset with substantial luma changes. Idle frames never add to FPS.

| Profile | Runs | NearRTC FPS | TailRemote six-repeat FPS | NearRTC code / foliage recovery |
|---|---:|---|---|---|
| 1000 random | 3 | 29.71 / 28.00–28.57 | 20.86–25.71 / 20.86–25.71 | 414–422 ms / 4317–4447 ms |
| 1000 handoff | 2 | 27.71–28.57 / 26.29–26.86 | 21.14–26.00 / 21.14–26.00 | 1647–1706 ms / missed |
| 500 random | 2 | 28.29–29.43 / 16.00–20.29 | 23.43–27.14 / 22.29–26.29 | missed / missed |
| 500 handoff | 2 | 27.71–28.00 / 20.57–21.14 | 23.43–26.00 / 22.29–24.57 | missed / missed |

TailRemote's six-repeat profile missed both deadlines in all nine runs.
At 1000 kbps with random loss, NearRTC used 774–776 kbps forward and
TailRemote used 272–279. With a continuous feed TailRemote used 676–680,
restored foliage in 3245–3432 ms, and restored code in 963–1048 ms.
Its left text score was also higher with continuous input. The previous
NearRTC four-second GOP, with the same protection and nominal rate as
the new sender, reached the code threshold in 517–546 ms at 1000 kbps
and missed the foliage deadline in both trials. At 500 kbps,
NearRTC's higher ID rate masks fewer substantial motion changes.
These small, simulated samples show a tradeoff between smoothness, traffic
and detail. They do not establish a 30 FPS floor or universal advantage.

As a separate offline sanity check, disabling the measurement barcode
and decoding every encoded frame locally gave the following sampled SSIM
from stop to last idle tick. At 550 kbps the code rose from 0.691 to 0.986
and the foliage from 0.221 to 0.945. At 225 kbps the corresponding results
were 0.661 to 0.927 and 0.221 to 0.703. These exclude loss and playout.
The barcode can consume a meaningful fraction of a very small budget.

## Sender

Use the supervised [desktop sender](FOCUS.md#run) with the additional options
`--desktop-settle --protect --desktop-kbps 550` for the 1 Mbps profile or 225
for the 500 kbps profile. These lock the video rate. The existing estimator
is available by omitting the rate. Its choices were outside this experiment.
The change is opt-in. The sender still emits one ordinary H.264 stream.
It never removes slices or individual packets to enforce the rate.

* While moving, pixelate only detected changes. Cache an unfiltered copy at
  output resolution. When the full input repeats or capture goes quiet,
  immediately clear the motion mask and feed that copy to x264. Real input
  preempts the fill. The encoder can spend subsequent P frames describing
  detail that did not fit into the last moving frame.
* At 30 Hz the first 150 idle ticks provide up to five seconds of refinement.
  After that send every third tick to stay below the transport's 120 ms gap
  detector on a healthy path. The CLI waits 50 ms for the next raw frame
  before inferring silence, retains a single outstanding read and stops on EOF.
  The benchmark supplies explicit silent ticks starting one frame after motion.
  A frozen capture source is indistinguishable from intentional silence on stdin.
* The four-second GOP rolls over on the first changed picture at or after
  the deadline. Periodic keyframes during stillness can erase accumulated
  detail. An explicit refresh can still force an IDR with the usual cooldown.
  With both flags enabled the Rust sender adds one parity shard for frames of
  up to seven fragments, otherwise using the existing two per group. The
  receiver and the frame format are unchanged.
* The unmarked live path has no feedback about visual SSIM. The five-second
  timer is a budget, not a guarantee of convergence. The last displayed frame
  can stay blurred. Sustained refinement costs more traffic than short bursts.

## Experiment

TailRemote is pinned to [aeb64bb](https://github.com/lewisorton/tailremote/tree/aeb64bb4d9c464598ba08d858b5579ca5a609117).
The comparison uses its Linux sw_x264 encoder, native TailRTC host and web
client. The lab replaces OS capture and signaling. It schedules repeats using
the [Hyprland capture intervals](https://github.com/lewisorton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/linux/src/capture/tr_capture_hypr.c#L361-L377)
of 35, 50, 70, 95, 120 and 150 ms with cumulative deadlines. A
[keyframe request](https://github.com/lewisorton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/linux/src/host/tr_host_media.c#L250-L257)
during silence triggers an immediate refresh and rearms the remaining five.
Timestamps and feedback polling have 30 Hz granularity. Each sender allows
a forced refresh after eight ticks. Earlier exploratory runs without rearming
are excluded. This comparison does not exercise macOS or hardware codecs.

| CSV mode | Motion | During silence |
|---|---|---|
| settle | NearRTC adaptive pixelation and light protection | clean input from cache, defer periodic IDR |
| tail | TailRemote software encode | six repeats and on-demand refresh |
| old | NearRTC same budget and protection | continuous duplicate captures, original mask decay and regular four-second GOP |
| continuous | TailRemote software encode | continuous duplicate captures as a sensitivity check |

Both stacks see the same 4K source, 1080p output, 30 Hz source clock, paced
local network, Chromium and nominal 240.7 ms RTT. Each runs separately on one
Linux host with four CPU cores of quota. NearRTC uses the existing encrypted
UDP workers and WebCodecs viewer. The harness includes a local coturn hop.
The link serializes packets including UDP/IPv4 overhead without a hard queue
limit in these profiles. The two available capacities are 1000 and 500 kbps.
TailRemote gets 750 and 375 kbps of nominal video, NearRTC gets 550 and
225 kbps to reserve space for protection. The measured forward load counts
all modeled bits including drops, setup and drain divided by 11 seconds.
Equal capacity does not imply equal transmitted bytes.

Each seed drives 1% independent forward packet loss from 350 ms until
11 s. The handoff profile also drops all forward traffic at 1.45–1.57 s
and 5.95–6.07 s. It models brief outages without changing IP addresses.
Both blackouts must actually drop packets. Packet counts and timings differ
across senders, so a seed does not select identical damaged frames. The
browser and encoder run in real time. Missed source deadlines count against
the 30 FPS target. Trials with no valid final source frame are rejected.

The input scrolls through tick 45, holds to tick 120, then plays foliage
through tick 180 and holds to tick 330. The two transitions into a scene
are excluded from FPS. There are 105 motion updates over 3.5 seconds.
Frame IDs use a 60 Hz scale. Presentation callbacks read the CRC-marked
pixels of the HTML video. Count each displayed motion ID once, even if it
arrives after motion stops. Also count the subset whose right-hand region
changes by at least four luma levels at 574 of 57,344 sampled positions.
This second proxy is sensitive to codec noise and small movements. It cannot
indicate semantic accuracy. The longest internal gap excludes scene boundaries.

Compare each stopped frame to the corresponding unfiltered 1080p image.
The right region uses 8×8 luma SSIM windows on a 32-pixel grid. The left
text score uses a 16-pixel grid and only reference patches of contrast at
least 24. The recovery clock starts at the scheduled source stop, including
all encode, transport and playout delay. Recovery requires the correct scene
and a stop-or-later ID with right SSIM at least 0.90 sustained for 200 ms.
A displayed picture is held until replaced. Observe 2500 ms for code and
5000 ms for foliage. A blank time means no confirmed recovery. The final
1.5 s of drain never extends these windows. This is an engineering threshold
relative to 1080p, not a human readability or native 4K claim.

## Reproduce

Use the [video dependencies](README.md#reproduce-from-the-repository-root),
the coturn setup from [QHD](QHD.md), and the fonts and 4K fixture from
[FOCUS](FOCUS.md). Start at the repository root in the video environment
with a fresh output directory and the pinned checkout in `$work/tail`.

```bash
cargo build --locked --release --manifest-path crates/Cargo.toml --bin neartc-video
cd network-lab/video
dest="$work/settle"
source_file="$work/focus/desk.i420"
python -B settle_bench.py "$work/tail" "$source_file" "$dest/rounds"
python -B settle_bench.py "$work/tail" "$source_file" "$dest/rounds" --networks random --rates 1000 --start 3 --rounds 1
python -B settle_bench.py "$work/tail" "$source_file" "$dest/rounds" --networks random --modes old continuous
python -B score_settle.py "$dest/rounds" --csv "$dest/scores.csv"
python -B settle_report.py "$dest/rounds" "$dest/report.html"
python -B -m unittest discover
python -B check_desktop.py
```

Each JSON contains the source timestamps, injection counts, idle
capture schedule, browser samples, actual snapshot IDs, encoded sizes and
refresh requests. PNG names use the requested slot. Consult `desktop.captures`
and `pixels` for the real ID and display time. NearRTC saves received Annex B.
TailRemote saves the transmitted stream with a `.tx.h264` suffix. Both PNGs
and the scoring samples come from presented frames.
