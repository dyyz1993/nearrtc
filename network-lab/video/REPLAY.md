# Recovering a continuous drag across a short blackout

[Per-run scores](replay-results.csv) · [Earlier experiment](QUICK.md#continuous-motion) · [Test setup](SETTLE.md)

## Sender

Build the current Rust worker and update both Python endpoints. In the
[desktop sender example](FOCUS.md#run) use `--desktop-i420 --desktop-replay`.
This opt-in mode uses one authenticated path, one 1080p30 H.264 Main
stream from 4K I420 and the Quick idle-refinement policy. The viewer
needs the new transport support. Its H.264 decoder is unchanged. No tile
encoder, ROI metadata or partial H.264 frame is required. Keep stdin open
during pauses. The previous `--desktop-quick` mode remains available.

## Where the reported 111 ms went

On the original moving runs (seeds 103 and 104), Quick waited for a new
independently decodable picture after both outages on each run. It encoded
three IDRs per run including startup. TailRemote encoded only the initial
IDR. The old four-picture reorder window spans about 133 ms at 30 Hz.
The base RTT alone spans 7.2 pictures. A hole could leave the window
before a retransmission could arrive. The receiver then signaled a
reference break, and the Python viewer discarded dependent pictures until
a keyframe. Quick's existing tail cache addresses a different case, a
stall after an explicit pause.

The original rounded table reported 593 vs 482 ms. Using the raw browser
timestamps, the mean over the four outages was 592.2 vs 482.0 ms. For
each first qualifying new picture, split at its encoder completion time.
Quick took 316.1 ms from restoration to that completion vs 160.9 ms for
TailRemote. This includes waiting for a source ID that would actually be
displayed. After encoding it took 276.1 vs 321.1 ms. Treating all the
extra time as network propagation would have missed the larger cause.

At [TailRemote aeb64bb](https://github.com/lewisorton/tailremote/tree/aeb64bb4d9c464598ba08d858b5579ca5a609117)
the [RTCP parser](https://github.com/lewisorton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/tailrtc/src/rtp_rtcp.c#L673)
expands a Generic NACK packet ID and bitmask. The
[media loop](https://github.com/lewisorton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/tailrtc/src/tailrtc_media.c#L214)
keeps RTP history, rejects entries over two seconds old, limits RTX by
pacing credit, packets and a per-packet cooldown, and handles PLI/FIR
separately. The original captures do not record TailRTC's per-packet RTX
counters. The source establishes support for this mechanism. The traces
do not identify which repairs delivered each particular picture.

## What changed

* The sender keeps up to 32 recent encrypted motion records, each no
  larger than 7 KiB. A hold, keyframe or oversized record clears history.
  Entries expire for repair at 950 ms. Reconstructed data fragments get
  fresh path sequence numbers. The original encrypted record and its ID
  stay together. Repairs require an authenticated request from the active
  address. A batch costs at most 7 KiB including transport and IPv4/UDP
  overhead and starts at least 135 ms after the preceding batch.
* During motion, after at least 45 ms without a data shard, predict the
  next four missing records. Parity does not reset this clock. If the
  decoded prefix advances and another gap lasts at least 70 ms, a single
  follow-up can cover the newly exposed suffix. This addresses the case
  where jitter before a blackout caused a premature request. The regular
  prediction interval is 450 ms. Requests are spaced by at least 155 ms.
* The repair can itself lose a datagram. Send data first, then use
  remaining space in the same 7 KiB budget for XOR over runs of small
  records or the first spatial parity shard of a split picture. Keep
  enough XOR history to span the motion reorder window. This protects
  a single lost data packet where the corresponding check fits. A
  targeted request for specific shards stays selective.
* Observed gaps use a five-record mask plus a 16-bit shard map for the
  leading partial picture. Allow the existing XOR protection time to act
  on entirely absent frames. Complete later pictures can wait behind the
  missing reference for up to 21 records. After 550 ms with an observed
  hole, subsequent media uses the normal four-record window. A stalled
  socket also has a refresh timer. On failure the keyframe path is still
  available. No damaged reference is passed to H.264.
* Reserve motion repair capacity by reducing the weak-link video
  target from 265 to 245 kbps, tune x264 startup quantization, reuse
  filter scratch buffers and wrap the packed I420 array directly in
  PyAV. Only the changing area is pixelated. The test viewer can queue
  18 decoded frames during catch-up instead of seven. It still writes
  at most one per animation tick, and only actual changed presentations
  count. Catch-up can increase the 20 s mean without eliminating a stall.
  This comparison measures the whole configuration, including playout.

## Measurements

The main comparison pairs eight motion runs with cuts (seeds 103 through
110) and four random-loss controls (103 through 106). The Quick and
TailRemote inputs for 103 and 104 are the original captures that produced
the earlier 111 ms observation. We ran both controls again on each new
seed. Replay was run separately after code changes using the same fixture.
The final two seeds were first run on all three implementations after
the configuration was fixed. All arms use the same capture deadlines
and thresholds. The runs are timing-sensitive. A repeat with the same
seed can lose different packets.

On the **original two seeds** Replay averaged 439.5 ms vs 592.2 ms for
Quick and 482.0 ms for TailRemote, winning all four paired outages against
TailRemote. Its total traffic was 377.5 vs 385.3 kbps for TailRemote.
Replay changed 29.97 FPS across those two runs (1,197 of 1,198 updates).
Timely FPS fell from Quick's 27.57 to 26.17. The encoder finished the first
qualifying picture only 39.3 ms after the network returned, but it still
took 400.3 ms after encoding to reach the screen. The shorter wait for a
usable source ID more than offset the extra delay while the reference
chain recovered.

All 12 Replay pairs and all 12 Quick pairs passed both traffic checks.
"Gap" and "Age p95" average each run's longest change interval and
95th-percentile frame age respectively. All times are milliseconds.
"First text" is measured on the first qualifying picture after each outage.
Traffic rates are kbps. FPS uses unrounded counts.

| Scenario | Arm | Forward | Total | Changed FPS | Timely FPS | Text | Gap | Age p95 | Recovery | First text |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Cuts | Replay | 360.5 | 373.5 | 29.92 | 27.52 | 0.9628 | 408.0 | 383.9 | 459.3 | 0.9261 |
| Cuts | Quick | 353.1 | 366.1 | 27.87 | 27.03 | 0.9432 | 583.3 | 332.3 | 593.1 | 0.6031 |
| Cuts | TailRemote | 366.3 | 382.0 | 22.46 | 21.37 | 0.5501 | 446.4 | 351.5 | 475.6 | 0.5501 |
| Loss | Replay | 351.7 | 364.7 | 29.99 | 29.64 | 0.9632 | 229.0 | 323.5 | — | — |
| Loss | Quick | 360.3 | 373.4 | 29.22 | 28.10 | 0.9593 | 429.0 | 333.8 | — | — |
| Loss | TailRemote | 356.6 | 372.0 | 23.19 | 22.15 | 0.5501 | 400.3 | 351.3 | — | — |

Across 16 outages Replay recovered earlier than Quick every time and
earlier than TailRemote nine times. Replay averaged 16.3 ms faster than
TailRemote. The median was slower at 460.2 vs 452.7 ms. The worst recovery
was 521.2 vs 577.6 ms. A paired percentile bootstrap of the mean lead,
resampling the eight seeds as pairs of outages, yields a descriptive 95%
interval of −11.2 to +43.8 ms. This small sample includes tuning runs.
It gives no firm evidence of a consistent lead. The six additional seeds
averaged a 7.6 ms lead. On the two held-out seeds Replay averaged 455.7 ms
vs 485.7 ms for TailRemote, winning both events on 109 and losing both
on 110.

Replay encoded only the initial keyframe on all eight runs. It displayed
4,780 of 4,792 updates with sufficient change. Eight missed the capture
deadline, one did not reach the screen and three fell below the pixel
threshold. Of the changes, 384 were older than 350 ms. Only two runs
reached all 599 changes. The slowest second had 15 and the longest gap
was 500 ms (TailRemote 483 ms). Old pictures waiting for the reference
can still increase frame age and obscure a new action. This is the main
remaining tradeoff.

On 16 English screenshots per arm with cuts, mean character error rate
was 0.203% for Replay and Quick and 46.21% for TailRemote. On eight
loss-only screenshots per arm, the means were 0.360%, 0.225% and
46.21% respectively. These fixture-specific OCR results are sensitive
to small differences in punctuation and fonts. They do not establish
readability on every screen.

For the loss-only controls, three Replay runs displayed all 599 changes.
The fourth missed the visual threshold on one update. Text improved on
average, with two small declines vs Quick on seeds 105 and 106 (0.0011
and 0.0032). The worst loss-only second still contained 26 changes and
the worst gap reached 450 ms. A 30 FPS average does not establish uniform
frame pacing.

### Diagnostics before the final configuration

Two earlier six-seed passes used the same Quick and TailRemote controls.
The first one averaged 452.7 ms against 472.2 ms for TailRemote. An early
prediction just before the second blackout on seed 106 missed part of
the gap. A second request went out only after the first response, and
recovery took 666 ms. Adding the bounded suffix request addressed that
sequence in a deterministic unit test. In a new run a retransmission
lost a fragment on seed 105, an IDR was required and recovery took
1,285 ms. That pass averaged 513.4 ms over all twelve outages. The final
mode adds bounded parity on predictions. The unit test drops each packet
of a mixed repair batch in turn with later pictures already queued. The
measurements compare full configurations under live scheduling. They
cannot isolate the effect of each change from timing variations.

## Reproduction

Follow the [lab prerequisites and capture generation](QUICK.md#reproduction).
Use the pinned checkout above at `$work/tail`, the same 4K source and
a fresh output folder. From the repository root with the lab Python
environment active and coturn configured, run

```sh
cargo build --locked --release --manifest-path crates/Cargo.toml --bin neartc-video
cd network-lab/video
dest="$work/motion-replay"
python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/trials" \
  --rates 500 --start 13 --rounds 4 --networks moving moving_loss \
  --modes replay quick tail --tail-kbps 300
python -B settle_bench.py "$work/tail" "$work/focus/desk.i420" "$dest/trials" \
  --rates 500 --start 17 --rounds 4 --networks moving \
  --modes replay quick tail --tail-kbps 300
python -B score_replay.py "$dest/trials" --ocr --csv "$dest/replay-results.csv"
python -B replay_report.py "$dest/trials" "$dest/report.html"
```

The source is a 190-picture loop, sampled at 30 Hz for 20 s. The first
picture sets the reference. Every one of the following 599 slots counts,
including source deadlines missed, undisplayed frames and subthreshold
changes. The [motion scorer](score_moving.py) needs at least
574 of 57,344 right-side samples to change by four luma levels. A timely
picture is at most 350 ms old. The slowest wall-clock second uses the
19 fixed one-second intervals from second 1 through 20, excluding startup
and drain. Recovery is measured from link restoration
to the first such **changed** picture captured at or after restoration,
regardless of age. Late pre-cut pictures cannot end the outage. The
left text statistic is each run's median luma SSIM on high-contrast
reference patches, averaged across runs. Tesseract checks the printed
English lines in two browser snapshots (source IDs at or just after
72 and 312). Neither measure assesses motion detail.

These are sequential, real-time trials on one Linux host with four CPU
cores of quota. The H.264 encoders, UDP transports, coturn and Chromium
playback run locally. Signaling, capture and the network are simulated.
The TailRemote arm uses the Linux sw_x264 encoder, native TailRTC and its
web viewer. Both directions have 500 kbps capacity, 240.7 ms base RTT,
and no hard queue limit. Only the forward direction loses packets, with
1% random loss from 350 ms, plus 100% loss at 1.45–1.57 and 5.95–6.07 s
for `moving`. The `moving_loss` control omits both cuts. Seeds match the
random stream. Different packet timing and packet counts can change which
pictures are damaged. Forward and total IPv4/UDP bits, including overhead,
feedback, loss, retries and drain, must **each** match TailRemote within
10% before rounding. No physical handover or hardware codec was tested.
