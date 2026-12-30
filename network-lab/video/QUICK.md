# Desktop recovery on a narrow link

[Stop and recovery trials](quick-results.csv) · [Continuous motion trials](moving-results.csv) ·
[Previous automatic policy](AUTO.md) · [Capture and reference implementation](SETTLE.md)

## How to run the sender

Update the Rust worker and Python supervisor on both endpoints. In the
[desktop sender example](FOCUS.md#run), use the following sender options.

```sh
--desktop-i420 --desktop-quick --desktop-refill-kbps 36
```

This is an opt-in, single-path experiment for 3840×2160 I420 at 30 Hz.
It sends one 1920×1080 H.264 Main stream. No tiles, decoder ROI, selective
NAL truncation or custom decoder are required. A quiet capture pipe must
stay open. EOF ends the session. The previous `--desktop-auto` mode is
available for comparison. The refill option accepts 1–135 kbps. It controls
the credit for late refinement on the slow path, with an additional limit
of 27% of estimated capacity. It does not cap instantaneous bitrate or
total traffic. The default is 135. The 36 setting is called `budget` below.

## What changed

* The prefilter keeps an unmodified previous picture and processes only
  the aligned rectangle enclosing active cells. Static pixels inside the
  rectangle retain their input values. Quick mode adjusts x264 quantization
  curve compression and inter deadzone. Motion preempts any pending fill.
* Encrypted motion records up to 1145 bytes go out immediately. A single
  XOR datagram covers up to four adjacent small pictures, including lengths.
  The receiver can recover one missing record per group even if parity
  arrives first. The normal ordered and authenticated media path still
  checks each record. Larger pictures, holds and keyframes retain per-picture
  protection. The benchmark viewer primes its media track with the first
  decoded picture and uses a 22 ms startup guard. A second presentation
  of the same ID adds no score.
* Wait three 30 Hz ticks since the last change to confirm a pause. After
  at least three consecutive deltas, protect up to the last three pictures
  once, up to 6000 cached bytes, with fresh outer packet numbers. Covered
  requests are suppressed for 380 ms. A gap outside this range can still
  trigger repair or a keyframe. In a confirmed hold, the feedback period
  goes to 300 ms after 200 ms of silence. New media wakes regular feedback.
* A clean input picture and a short burst restore high-priority detail.
  Additional fills require a live receiver pulse and repayment of the
  estimated wire cost. The initial debt is limited to six seconds.
  Late fills pay their entire cost. Quiet time never accumulates credit
  for an unbounded burst. On the slow path, gradual refinement stops at
  42 pictures or a soft extra payload budget of 210 kB for large changes
  and 50 kB for small ones. A maintenance picture after nine quiet seconds
  preserves the reference before a ten-second keyframe would erase detail.
  The higher-bandwidth branch still requires two independent good samples.
* During sustained motion, allow 600 encoded pictures per GOP in Quick
  mode. Keep explicit refresh requests and the normal initial keyframe.
  Reduce the VBV buffer from 212 to 96 kbit only for a subsequent motion
  IDR on a weak link. Restore the normal buffer on the next motion or
  initial clean frame. The 21 Quick and budget pause runs each had only
  the initial IDR, so this adjustment only affected the moving benchmark.

## Repeated measurements

Linux, four CPU cores of quota, software codecs, local UDP and coturn,
Chromium playback, 240.7 ms base RTT, 500 kbps each direction and 1%
independent forward loss from 350 ms. The cuts add 100% forward loss
at 1.45–1.57 and 5.95–6.07 seconds. TailRemote uses pinned
[aeb64bb](https://github.com/lewisorton/tailremote/tree/aeb64bb4d9c464598ba08d858b5579ca5a609117)
Linux sw_x264, native TailRTC and web viewer with the six Hyprland capture
intervals and key-request rearming. Capture and signaling are simulated.
The benchmark includes encoder time, browser presentation, actual packet
sizes, retries, feedback, drops and drain. It has no hard queue limit.
Matching requires **both** forward and bidirectional IPv4/UDP bit totals
within 10% of the reference, before rounding, per seed and profile.

### Stops and short outages

The 11 s fixture contains 105 motion updates over 3.5 s. Stationary
refinements and duplicate IDs never increase FPS. A changed picture needs
at least 574 of 57,344 samples with luma difference of at least four.
Timely pictures must also be at most 350 ms old. See [scoring](SETTLE.md#experiment)
for the sampling regions. Each row is the mean across eligible runs.
Rates are kbps. Blank recovery times in the CSV mean no confirmed crossing.

| Profile | Sender | Pairs | Forward | Both | Display FPS | Changed FPS | Timely FPS | First text SSIM | Texture after 5 s |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Cuts, matched | Quick | 5 | 169.4 | 178.7 | 30.00 | 29.94 | 29.60 | .897 | .569 |
| Cuts, matched | TailRemote | 5 | 182.9 | 192.7 | 25.66 | 24.40 | 22.29 | .509 | .255 |
| Loss, matched | Quick | 5 | 164.0 | 173.2 | 29.94 | 29.94 | 29.66 | .893 | .536 |
| Loss, matched | TailRemote | 5 | 159.5 | 168.7 | 24.91 | 23.60 | 22.80 | .516 | .255 |
| All short weak | Quick | 12 | 167.3 | 176.5 | 29.98 | 29.90 | 29.52 | .895 | .556 |
| All short weak | TailRemote | 12 | 171.2 | 180.8 | 25.31 | 24.05 | 22.55 | .511 | .255 |

In ten matched runs Quick showed 1049/1050 motion IDs. 1048 changed
and 1037 were timely. Eight runs reached 30 changed FPS. Across all
twelve runs one update missed its send deadline, three presented updates
fell below the change threshold and 16 changed pictures arrived late.
The two mismatches were cut seed 92 (less traffic) and loss seed 96
(more traffic). Both stay in the CSV. The median text edge score per
run averaged .887 vs .511 in the ten matched pairs. English calibration
line character error at slot 312 averaged 0.07% vs 51.37% on that crop.

Both cuts end 70 ms after a scheduled stop. In the five matched pairs,
the first displayed stop-or-later ID arrived on average 253 ms after the
cut ended vs 455 ms for TailRemote. Requiring an ID strictly **after**
the stop gives 394 vs 485 ms. The 95th percentile of motion frame age
averaged 319 vs 444 ms. The mean longest internal gap was 203 vs 360 ms.
For the four seeds shared with the previous automatic policy, post-cut
delay went from 489 to 259 ms and total traffic from 201 to 177 kbps.
Only one of those four pairs matched that previous policy's traffic.

The HD criterion is right-hand luma SSIM of at least .90 for 200 ms
against the unfiltered 1080p reference. All ten matched Quick runs met
it for code in 848 ms on average from the stop. TailRemote met it in none
within 2.5 seconds. Neither reached it for foliage within five seconds.

### Long holds and capacity changes

The 30 s experiment extends only the last hold to 24 s. The 36 kbps
refill setting was chosen after observing the first control and default
traces. It kept both pairs within the traffic criterion. Mean total usage
was 87.6 kbps vs 84.7 for TailRemote. Foliage SSIM was .763 vs .207 at
the end. Neither reached .90. At 135 kbps refill, Quick averaged 131.2
kbps total and reached .90 after 21.92 s in both trials. That faster
result exceeds the matched budget. The previous automatic policy averaged
103.3 kbps and ended at .424.

Two new 90 s trials kept the same 36 kbps refill and held the last
picture for 84 seconds. Both matched TailRemote on both traffic measures.
Average forward use was 42.0 vs 43.4 kbps and total use was 46.0 vs
46.8 kbps. The small averages include the long idle period.

| Sender | SSIM 24 s | SSIM 45 s | SSIM 60 s | SSIM 84 s | Time to .90 from stop |
|---|---:|---:|---:|---:|---|
| Quick, 36 kbps refill | .763 | .876 | .901 | .909 | 60.44 and 59.03 s |
| TailRemote | .211 | .201 | .201 | .201 | Neither within 84 s |

A first run of seed 101 hit the six-second debt ceiling on a 20,584-byte
late fill. After changing the policy to charge the full cost in that phase,
we reran that sender and seed. The table uses the rerun. Before the fix the
same sender reached .90 after 59.07 s. Seed 102 and both 30 s runs stayed
below the ceiling. Variability in encoding and delivery prevents assigning
the entire difference to the pacing change.

When the link rose to 3 Mbps 100 ms after the last stop, Quick recovered
foliage in 1.521 s from the capacity change vs 1.784 s for previous auto.
All three pairs matched that reference at 416.9 vs 423.6 kbps total.
TailRemote averaged 169.2 kbps here, so this is a separate comparison.

### Continuous motion

See the [follow-up on motion repair](REPLAY.md) for the latency breakdown,
new transport option and repeated measurements.

The 20 s stress cases loop 190 changing frames (60–203 then 0–45),
including scene transitions, at 30 Hz. Source frames 46–59 duplicate frame
45 and are excluded in both arms. At the 1080p reference every consecutive
step in this cycle, including wraparound, changes at least 6475 of the
57,344 luma samples by at least four. There are 599 updates following
the initial reference. The same two cuts occur during ongoing motion in
`moving`. The `moving_loss` case has only random loss. After each outage,
the latency clock runs until the first presented change **captured after
the link came back**. The gap and frame-age metrics use changed pictures.
These timings are separate from the stop-and-refine scores above.

In the [first stress runs](moving-before.csv), the 120-picture GOP fired
a 12 kB IDR just before the second outage on each seed. The receiver then
needed another IDR. Average post-cut delay was 846 ms vs 648 ms with
TailRemote. We kept these measurements and repeated both Quick profiles
on both seeds after the GOP and VBV changes, using the original TailRemote
measurements as controls.

After observing the gap in traffic against TailRemote at 375 video
kbps, we chose a second video target of 300 kbps before running the
[additional control](moving-300.csv). Both controls use the same 500 kbps
link and the same loss model. The Quick traces are identical in these
two comparisons.

| 20 s input | Sender and video target | Pairs | Both kbps | Changed FPS | Timely FPS | Text SSIM | Mean longest gap | Post-cut delay |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| Cuts | Quick 265 | 2 | 366.3 | 27.95 | 27.58 | .949 | 566 ms | 593 ms |
| Cuts | TailRemote 300 | 2 | 385.3 | 21.71 | 20.71 | .550 | 459 ms | 482 ms |
| Cuts | TailRemote 375 | 2 | 462.9 | 20.61 | 10.25 | .555 | 600 ms | 648 ms |
| Loss | Quick 265 | 2 | 369.5 | 28.80 | 28.13 | .953 | 699 ms | — |
| Loss | TailRemote 300 | 2 | 373.6 | 22.72 | 21.51 | .550 | 467 ms | — |
| Loss | TailRemote 375 | 2 | 445.3 | 21.04 | 18.91 | .555 | 475 ms | — |

All four pairs matched TailRemote at 300 kbps. None matched it at 375.
Quick had better average frame rates and static text scores. With the
matched control it still took 111 ms longer to show a fresh action after
an outage. With only random loss the longest gap was 648 or 750 ms for
Quick. Neither average FPS nor a percentile can rule out isolated stalls.

A two-run diagnostic tried requesting an earlier IDR when consecutive
feedback reports 55–110 ms apart showed no new bytes during a drag. It
averaged 535 ms after cuts, but generated nine early requests across
four cuts, reduced changed FPS to 27.65 and lowered the text score from
.949 to .915. This trigger is excluded from the shipped policy. Its traces
are in the separate `anticipate` directory in the trial archive.

### Scope

Short controls for seeds 91, 92, 95 and 96 and recovery controls for
91–93 come from the previous automatic experiment. All Quick data, the
short seed 99 and 100 pairs, long holds and continuous motion cases are
fresh. Tests ran serially and paired by source signature, loss schedule
and seed. Identical random seeds can damage different pictures because
packetization differs. Small samples, CPU scheduling, x264 thread behavior
and barcode readability limit generalization. Scores reflect this fixture
and a 1080p reference. Cross-machine behavior, hardware encoding and macOS
remain unmeasured.

The 20 s pilot that included the 14 duplicate frames was retired before
the main moving runs. The pilot had one effective stop during a cut.
Only the first pair finished before the fixture correction. The two
remaining source segments are shared by both clients.

## Reproduction

Use the environment and pinned source from [SETTLE](SETTLE.md#reproduce)
and a new output directory. Start in the repository root.

```bash
cargo build --locked --release --manifest-path crates/Cargo.toml --bin neartc-video
cd network-lab/video
dest="$work/rapid"
for start in 1 5; do
  python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/trials" \
    --rates 500 --start "$start" --rounds 2 --networks random handoff --modes quick auto eco lean tail
done
python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/trials" \
  --rates 500 --start 9 --rounds 2 --networks random handoff --modes quick tail
python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/trials" \
  --rates 500 --start 1 --rounds 3 --networks recovery --modes quick auto eco lean tail
python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/trials" \
  --rates 500 --start 1 --rounds 2 --networks sustained --modes quick auto tail budget
python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/trials" \
  --rates 500 --start 11 --rounds 2 --networks extended --modes budget tail
python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/moving" \
  --rates 500 --start 13 --rounds 2 --networks moving moving_loss --modes quick tail
# Reuse the exact same Quick observations with a lower TailRemote target.
mkdir -p "$dest/moving-300"
cp -l "$dest"/moving/*-quick.* "$dest/moving-300/"
python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/moving-300" \
  --rates 500 --start 13 --rounds 2 --networks moving moving_loss --modes tail --tail-kbps 300
python -B score_quick.py "$dest/trials" --ocr --csv "$dest/quick-results.csv"
python -B score_moving.py "$dest/moving" --csv "$dest/moving-results.csv"
python -B score_moving.py "$dest/moving-300" --csv "$dest/moving-300.csv"
python -B quick_report.py "$dest/trials" "$dest/report.html" --moving "$dest/moving" "$dest/moving-300"
python -B -m unittest discover
python -B check_desktop.py
python -B check_restarts.py
```

The standalone HTML embeds the browser samples and example images.
For short holds it uses the last displayed received NearRTC picture,
decoded by FFmpeg, and a browser PNG for TailRemote. Text examples and
long-hold examples are Chromium captures. Each example shows its actual
presentation time. Every scored measurement comes from the browser.
