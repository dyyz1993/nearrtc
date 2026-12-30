# Showing the newest action after a stall

[Per-run data](latest-results.csv) · [Previous Replay mode](REPLAY.md) · [Capture and setup](SETTLE.md)

## Using the experiment

Update both workers and both supervisors. In the [desktop example](FOCUS.md#run)
select `--desktop-i420 --desktop-latest` on the sender. The receiver still
outputs complete H.264 access units in order. A raw H.264 pipe cannot tell a
player which decoded pictures to present. The viewer in `mobility.html`
implements the display policy. Use its `paced` view with the `latest` URL
flag, or run the Latest trial below. Other players must make the same
decision **after** decoding. Existing Replay and Quick modes remain selectable.

## Tracing the 500 ms gap

On the previous seed 109, the source encoded consecutive IDs 1078 and
1080 at 17,976 and 18,009 ms. Their complete access units reached the
viewer at 18,288 and 18,787 ms. Decoder callbacks followed at 18,291
and 18,790 ms, and the pictures appeared at 18,314 and 18,814 ms.
The wait for the missing fragment of transport record 538 blocked
successors. One 499 ms delivery gap explains nearly all of the 500 ms
display gap. After release the old player still displayed each queued
picture at the next animation tick.

## Transport and presentation

* Latest keeps a 1080p floor, the existing 64-pixel maximum mosaic block
  on motion and the original 245 kbps startup setting. On a weak link it
  budgets 235 kbps for motion and uses x264 qcomp 0.32. Fast links retain
  the existing rate estimator. No encoder ROI or independently encoded
  screen tiles are required.
* During weak-link motion the Rust sender transmits each encrypted
  record immediately. Across eight consecutive records it pairs 0 with
  4, 1 with 5, 2 with 6 and 3 with 7. The XOR for each pair is sent
  four transmission slots after its second member. A contiguous erasure
  of at most four slots in a steady stream misses at most one of the
  three transmissions for each pair. Slots are records, not packets.
  Live capture jitter, other losses and the phase at a pause can break
  the assumption. A terminal partial group is flushed at the next
  boundary. Independent pictures use the existing protection.
* A check covers the two lengths and ciphertext payloads and travels in
  authenticated, MTU-sized datagrams. The receiver retains recent complete
  records to repair either member. Reassembly tolerates reordered shards,
  rejects inconsistent lengths and releases complete records in order.
  Missing records also remain eligible for selective requests once two
  more IDs have arrived. There is no speculative four-record request
  during this mode. A broken reference still falls back to a keyframe.
* The viewer sends all intact pictures through WebCodecs. If the gap
  since the last write exceeds 165 ms or six pictures are waiting, for
  the next 165 ms each animation tick closes superseded decoded outputs
  and writes the newest available one. A short queue outside recovery
  keeps normal pacing. The selected mode can display fewer pictures
  than Replay in exchange for more recent actions. No repeated output
  counts towards FPS.

## Measurements

All ten blackout comparisons passed both traffic checks. FPS counts
changes at the display. Durations below are milliseconds. The gap is
the **single** longest interval between changes across all ten runs.

| Mode | Total kbps | Changed FPS | Timely FPS | Text SSIM | First change | First change age | Three fresh changes | Worst gap |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Latest | 405.6 | 27.73 | 27.07 | 0.9621 | 390.2 | 253.6 | 515.3 | 417 |
| Replay | 372.8 | 29.92 | 27.58 | 0.9626 | 454.8 | 424.8 | 672.0 | 500 |
| TailRemote | 381.6 | 22.43 | 21.33 | 0.5501 | 470.9 | 342.5 | 784.3 | 483 |

* Latest used 6.3% more total traffic than TailRemote. It led on 19 of
  20 first changes and 15 of 20 three-change recoveries. Its mean
  first-change lead was 80.6 ms. A paired percentile bootstrap resampling
  ten whole seeds gives a 95% interval of 62.1–99.7 ms for that mean
  within this simulation. Eight seeds were used during development.
  On the two fresh seeds, Latest led on 3/4 first changes, averaging
  395.2 ms against 452.0 ms. For the second cut on 112 the times were
  462.2 and 461.4 ms. The next decode gap after ID 380 lasted 253 ms,
  delaying three fresh changes to 812 ms against TailRemote's 528 ms.
* All 5,985 transmitted Latest pictures decoded, including the initial
  pictures. The viewer skipped 436 decoded pictures. Three further
  updates missed the change threshold. Capture missed 15 slots.
  No Latest run displayed 599 changes. 101 of 190 wall seconds fell
  below 30 changes, with a low of 14. Draw wait fell from 63.8 ms in
  Replay to 20.1 ms in Latest. Mean first-change text SSIM went from
  0.9262 to 0.9307, while the full-run text score fell by 0.0005.
  Mean OCR character error over 20 samples per arm was 0.072% in
  Latest, 0.198% in Replay and 46.21% in TailRemote. This test covers
  fixed English text at two checkpoints per run.
* The specific 1078 to 1080 gap on seed 109 measured 49.9 ms in Latest.
  The longest gap on that run was 367 ms. Across ten seeds, gaps of at
  least 400 ms fell from six in Replay to one in Latest. Gaps of at
  least 200 ms increased from 29 to 44. Packet timing changes between
  runs, so this does not establish a hard upper bound.
* In four runs with random loss alone, Latest averaged 28.67 changes/s
  at 403.0 kbps. Replay averaged 29.99 at 364.7 kbps and TailRemote
  23.19 at 372.0 kbps. Only 103 and 105 met both traffic checks.
  There Latest averaged 28.90 against TailRemote's 22.56 changes/s.

### Method

The [previous setup](REPLAY.md#reproduction) supplies the same 4K desktop,
190-frame motion cycle, software H.264, local UDP, coturn, Chromium, and
the pinned TailRemote Linux sw_x264, native TailRTC and web viewer. Each
20 s run supplies 599 updates after the initial frame at 30 Hz. Both
directions have 500 kbps capacity. Base RTT is 240.7 ms. The forward
path loses 1% of packets from 350 ms. In the blackout scenario the
same path also drops all packets during 1.45–1.57 s and 5.95–6.07 s.
The simulation runs on one Linux host. There is no physical handoff,
Mac or hardware codec in these measurements. A seed fixes the random
stream. Packetization and scheduling determine which pictures are lost.

We reused the previous Replay and TailRemote traces for seeds 103–110
with cuts and 103–106 without cuts. Latest was measured separately on
those seeds. The two new seeds 111 and 112 were reserved until the
configuration was fixed and run with all three implementations in
alternating order. All captures have the same source signature.
For each profile and seed both forward and total IPv4/UDP bits must
be within 10% of TailRemote before rounding to qualify as matched.
The full results include unmatched trials.

* Recovery begins at restoration and ends at the first changed picture
  captured at or after restoration. A change requires 574 of 57,344
  sampled luma positions to move by four levels or more. Timely FPS
  additionally restricts source age to 350 ms.
* Draw wait is the interval between the WebCodecs callback and observed
  display of that first qualifying picture. The TailRemote WebRTC player
  does not expose an equivalent callback. Source age is measured from
  the capture slot to display and is available for all three players.
* The additional catch-up measure requires three consecutive changed
  pictures at most 250 ms old, with adjacent display gaps at most
  100 ms. The clock runs from restoration through the third display.
  An unconfirmed run has a blank value. Gaps and the worst full wall
  second include non-blackout stalls. Wall seconds exclude startup and
  drain. The earliest interval is [1, 2) seconds.
* Text SSIM uses the median sampled high-contrast left-hand patches per
  run. OCR uses Tesseract on two English samples near source IDs 72
  and 312. These measure only the static test content. The motion area
  may remain pixelated.

## Reproduction

From the repository root with the [lab dependencies](README.md#reproduce-from-the-repository-root),
[fixture](FOCUS.md) and [coturn environment](QHD.md) in place, run

```sh
cargo build --release --locked --manifest-path crates/Cargo.toml --bin neartc-video
cd network-lab/video
dest="$work/latest"
python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/trials" \
  --rates 500 --start 13 --rounds 4 --networks moving moving_loss \
  --modes latest replay tail --tail-kbps 300
python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/trials" \
  --rates 500 --start 17 --rounds 6 --networks moving \
  --modes latest replay tail --tail-kbps 300
python -B score_replay.py "$dest/trials" --latest --ocr --csv "$dest/latest-results.csv"
python -B replay_report.py "$dest/trials" "$dest/report.html" --latest
```

These commands regenerate all arms. For reuse of archived controls, copy
only the earlier Replay and TailRemote files, run just `--modes latest`
without `--tail-kbps` for their seeds, and run all arms on the fresh seeds.
