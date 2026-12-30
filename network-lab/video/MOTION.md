# 1440p60 motion and recovery

[Paired trials](motion-results.csv) · [Real-time encoder](live-results.csv) ·
[Adaptive CLI](RESUMPTION.md#adaptive-sender) · [Earlier comparison and setup](QHD.md)

## Where frames went

One diagnostic run with the original canvas reader decoded 1,285 of 1,320
pictures but recorded only 983 distinct CRC-valid IDs. P95 read time was
19.17 ms against a 16.67 ms frame interval. The common viewer now reads
narrow YUV strips from the displayed VideoFrame. P95 dropped to 0.2–0.3 ms
in the steady runs. This changes measurement overhead for **both** sides.
The old and new FPS numbers cannot isolate a transport improvement.

Decoded frames also arrived in clumps. NearRTC now feeds one picture per
animation tick after buffering up to five pictures or 80 ms at startup,
evicting the oldest above seven. This costs latency. Catch-up bursts in
the impairment process could overflow the coturn socket even on a clean
link. One diagnostic showed 65 kernel drops there. The common emulator
now drains at most five datagrams per wake and spaces batches. Use
`--view legacy` for the earlier harness and `--view crop` to omit paced
playout with the new reader. A missing H.264 reference can block display
until an IDR. Optional parity repairs up to two missing shards per group
of at most 14 encrypted data shards. The receiver skips incomplete frames
and requests refresh on a gap, limited to once per 250 ms.

## Paired results

Each three-run cell is a median. Values separated by a slash give NearRTC
then TailRemote. The parity row uses the same three TailRemote controls.
The loss rows use parity on NearRTC. Each of the last three rows is one pair.

| Workload | Display FPS | P95 age ms | Forward Mbps |
|---|---:|---:|---:|
| 18 Mbps, parity off | 59.59 / 53.95 | 261.5 / 230.2 | 13.85 / 13.65 |
| 18 Mbps, parity on | 59.68 / 53.95 | 277.2 / 230.2 | 16.39 / 13.65 |
| Loss, 1 s GOP | 56.27 / 45.00 | 263.3 / 314.3 | 11.16 / 9.24 |
| Loss, 250 ms GOP | 57.77 / 47.09 | 259.2 / 292.0 | 11.63 / 9.65 |
| 6 Mbps, 600 ms media RTT | 59.77 / 55.23 | 431.8 / 364.4 | 4.62 / 4.56 |
| Bandwidth steps | 23.09 / 18.82 | 262.0 / 313.0 | 3.19 / 3.26 |
| Severe dip | 19.09 / 17.32 | 265.2 / 297.1 | 2.67 / 2.65 |

With parity, steady FPS was 59.77, 59.55 and 59.68. All 63 measured
non-overlapping display seconds reached 58. Longest gap was 52.8 ms.
Without parity one run had a 316.2 ms gap. The three protected runs had
zero reported repairs, so the difference alone cannot prove a parity benefit.
High fixed latency permits smooth motion but leaves controls feeling delayed.

### Loss detail

The 18 Mbps profile uses a 9.6 Mbps target. Forward loss is 1% at 4–8 s,
then 100% at 11.15–11.21 and 15.62–15.87 s. Seeds 41–43 are shared.
Different packetization changes the exact drops. The timings below start
when the link returns and end at the first of three new post-return
pictures within 200 ms. Already queued pictures cannot qualify.

| GOP | FPS from 1% window | After 60 ms cut | After 250 ms cut | Source SSIM |
|---|---:|---:|---:|---:|
| 1 s | 60 / 20.75 | 990 / 737 ms | 309 / 312 ms | 0.9032 |
| 250 ms | 58.25 / 18.25 | 240 / 216 ms | 313 / 304 ms | 0.8773 |

A cut just after an IDR can hurt more than a longer cut near the next
IDR. Short GOPs trade fidelity for faster recovery in some phases. Actual
encoded rates were 8.584 and 9.019 Mbps. A sparse check compared 128 luma
sites on each readable displayed picture with a local decode of that exact
bitstream. Neither side had pictures with four or more differences of at
least 16. Local corruption outside the samples, unreadable barcodes and
compression blur are blind spots. A held frame is counted as a stall.

## Real-time encoder

The sender uses signed delivery counters and delay above a rolling floor.
It cuts rate on growing queues, then probes upward after stable delivery.
No network schedule is supplied to the controller. A switch starts a new
H.264 encoder with an IDR. Periodic keyframes are one second apart with
additional refresh on request. The sender can skip ticks when behind in
the timed benchmark. The raw CLI expects paced input.

| Target kbps, excluding overhead | Size | FPS |
|---|---|---:|
| 14400, 9600 | 2560×1440 | 60 |
| 4800, 2400 | 2560×1440 | 30 |
| 1200 | 1280×720 | 15 |
| 500 | 854×480 | 15 |
| 190 | 480×270 | 15 |
| 85 | 320×180 | 5 |

With parity and the 14.4 Mbps ceiling, 18 Mbps trials gave 58.77,
59.18 and 58.32 FPS. 55/63 display seconds reached 58. Median P95
age including live input scheduling and encoding was 314.5 ms.
The encoder switched frequently between the two full-size 60 Hz levels.

A separate headroom experiment with `--reserve` capped the top target
at 9.6 Mbps. FPS was 48.50, 57.41 and 59.86 with 49/63 seconds at 58+.
Run one briefly downgraded to 480p despite a steady link. Run two held
1440p but had a 300 ms stall. Run three was smooth. Keep the higher
default pending longer tests separating CPU scheduling from congestion.

* Steps at 0/4/9/14/18 seconds used 18/2/0.4/8/18 Mbps. Displayed
  source-window FPS was 16.25 at 5–9 s, 15 at 10–14 s and 41.5 at
  18–22 s. The 60 Hz setting returned at 20.23 s. Max gap 1.084 s.
* Severe dip at 0/4/11/17 seconds used 18/0.15/3/18 Mbps. FPS was 5 at
  5–11 s, 18.6 at 12–17 s and 59.75 at 18–22 s. Max gap 1.183 s.
  The live bandwidth tests ran once each without parity. Overloaded
  queues drop new packets beyond 230 ms of scheduled backlog.
* Live loss with parity ran once. FPS was 57.27 overall, 60 in the 1%
  window. Fresh recovery took 319 and 459 ms. No matched luma reference
  was available here. The controller can undershoot 15 Hz during a
  switch. Below the lowest sustainable rate even 5 Hz can fail.

## Scope and reproduction

As in [QHD](QHD.md), single Linux machine, four CPU quota, 22 s of
rd-bench, software codecs, real UDP, coturn and headless Chromium.
Media RTT 240.7 ms except where stated. Pinned TailRTC C and web
session versus Rust workers, Python supervisor and WebCodecs. Each pair
checks frame IDs and encoded SHA-256. Step pairs replay NearRTC's chosen
pre-encoded GOPs on TailRemote, excluding its own adaptive encoder.
Only NearRTC runs the separate live encoder series. Neither measures
desktop capture, physical display, user input or two independent machines.

FPS is distinct visible IDs divided by 22 s. Segment FPS groups IDs by
their original 60 Hz clock. The 58 FPS stability check uses 21 whole
one-second bins from first presentation in each run, excluding the tail.
P95 age starts at encoded frame submission. Live input age additionally
includes encoding and scheduling. Forward traffic includes IP and UDP.

Follow the [video setup](README.md#reproduce-from-the-repository-root)
through source generation, with coturn and OpenSSL headers installed.
Run serially from the repository root. The runner recreates the matrix
in a fresh folder. Trials can vary with scheduling and run order.

```bash
bash network-lab/video/run_motion.sh "$work" "$work/motion"
python -B "$lab/score_motion.py" "$work/motion"
python -B "$lab/motion_report.py" "$work/motion" "$work/motion-report.html"
```
