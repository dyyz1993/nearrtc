# Feedback-driven rate control

[RateController](../crates/nearrtc-scheduler/src/rate.rs) provides a per-path
pacing budget. Use one instance per route and direction. Feed disjoint receiver
windows with newly delivered bytes, packet counts, inferred gaps, the minimum
arrival-minus-send time and an RTT sample. Use monotonic timestamps. Fixed
clock offsets cancel against the path minimum. Reset on route or clock changes.
Long-term clock drift, competing senders, changing propagation delays and
reordered feedback need further validation.

The controller estimates excess delay, backs off when a queue grows and
reserves capacity to drain outstanding traffic after a sharp drop. Persistent
moderate loss with a flat queue limits probing to the pre-loss rate. This can
overestimate a shallow-buffer link where packets drop before a queue forms.
Use `target_bps()` to pace all traffic including repairs. `media_plan` also
applies that cap to the existing adaptive policy and returns `None` if no
tier fits. Callers must then reduce demand or suspend video. No live encoder
or browser is wired to this API yet.

The [EU240 experiment](../network-lab/video/EU240.md) also tests an opt-in
`RateController::for_burst_video` constructor. At 60 Hz it allows probing up
to half a frame of excess delay, waits one RTT to confirm a queue above one
frame and applies immediate congestion checks above two frames. Before saturation the burst startup
threshold allows up to 4% smoothed loss, and returns from drain rates only
apply after a measured ceiling. Waiting for confirmation risks slower
reactions to shallow buffers. The default controller below is unchanged.

## Reproduction on Linux

From the NearRTC root, with Python 3.10+, Git, a C compiler and Rust stable:

```sh
cargo test --locked --manifest-path crates/Cargo.toml --workspace
python3 -B network-lab/scripts/check_rate_udp.py
git clone https://github.com/lewisorton/tailremote.git /tmp/tailremote-reference
git -C /tmp/tailremote-reference switch --detach aeb64bb4d9c464598ba08d858b5579ca5a609117
python3 network-lab/scripts/compare_rates.py /tmp/tailremote-reference --extra 32
```

The UDP smoke check uses loopback sockets and the repository's userspace
proxy. It checks for backoff and recovery across 8 → 2.5 → 8 Mbps. Feedback
returns locally to the sender. The reported values are target rates.
This check is separate from the comparison.

The comparison compiles the external [TailRTC bandwidth estimator](https://github.com/lewisorton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/tailrtc/src/bwe.c)
in a temporary directory. Use a trusted checkout. Its C code remains outside
the NearRTC build. The adapter reports the most recent rate notified to the
encoder. TailRTC receives per-packet send events and RTCP TWCC feedback.
NearRTC receives window summaries of the same types of observations.
Neither controller sees the configured link capacity. Each drives its own
packet schedule, so packet counts and realized losses can differ.

## Measurement and results

[Per-scenario data](rate-comparison.csv) records eight development cases
and 32 additional seeded profiles. Each capacity lasts six seconds. Each
case uses a continuously backlogged source, evenly paced 1,200-byte packets,
the same initial rate from TailRTC's RTT initialization, 0.3–25 Mbps limits,
an unbounded FIFO, constant reverse delay, independent post-service loss
and 250 µs receive timestamp resolution. Feedback returns every 30–100 ms.
The last packets are scored by their eventual arrival, even past the sending
window. No retransmission, FEC, codec, decoding, rendering or jitter buffer
is simulated.

A packet counts toward timely throughput when it arrives within **half
the configured base RTT plus 50 ms** of sending. This chosen transport
budget includes serialization and queueing. Misses include loss and late
delivery. Excess delay subtracts half the base RTT and excludes lost packets.
Each row has equal weight. Percentiles are computed within a row before
averaging, so these are not pooled packet percentiles.

| Mean across 40 cases | TailRTC | NearRTC |
|---|---:|---:|
| Timely Mbps | 5.798 | 8.575 |
| Misses (%) | 19.91 | 10.43 |
| Excess p95 (ms) | 77.01 | 26.55 |
| Excess p99 (ms) | 153.81 | 84.11 |

Timely throughput increased in 40/40 cases. P95 excess delay increased in
14/40, all at 10–20% loss. In extra30, timely throughput rose from 2.234
to 7.990 Mbps while p95 excess delay rose from 1.446 to 44.714 ms.
The miss rate increased in seven cases and tied in one. The profile mix
and deadline affect these numbers. Two deterministic reruns check repeatability,
not statistical significance.

## End-to-end acceptance

TailRemote's [published benchmark](https://github.com/LewisOrton/remote-desktop-benchmark/tree/b6200eeb2aa10ffc5d8b37a529b6a8e7a0971fdd)
reads frame IDs from viewer recordings. Its [Windows 240 ms run](https://github.com/LewisOrton/remote-desktop-benchmark/blob/b6200eeb2aa10ffc5d8b37a529b6a8e7a0971fdd/results/v1.0/eu240/win_eu240_tailremote.json)
reports 53.22 delivered FPS, 11.41% frame drops and zero freezes over 200 ms.
These metrics cannot be inferred from packet throughput. Once a video path
exists, run both products on the same hosts, codec, resolution, bandwidth
budget and impairment trace. Record the same source workload and compare
unique frames, interval p95/p99, freezes and text recovery against source
images. Measure input-to-display latency separately.
