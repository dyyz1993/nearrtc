# 1440p video recovery and bandwidth

[Paired measurements](qhd-results.csv) · [Spatial quality](quality-results.csv) ·
[Restart supervisor](RESUMPTION.md)

These historical runs used the legacy full-frame pixel reader. See the
[new motion measurements](MOTION.md) for updated pacing, loss and adaptation trials.

## Findings

NearRTC recovered sooner in all four interruptions. TailRemote displayed
more new pictures in the first steady run at every 60 FPS link budget.
This is a mixed result. Each row represents one pair, with an extra
order-reversed pair at 12 Mbps. This sample cannot establish statistical
significance or general superiority.

| 18 Mbps at 60 Hz, 800 ms cut | NearRTC recovery | TailRTC + web recovery |
|---|---:|---:|
| Both peer IPs change | 1.327 s | 8.362 s |
| Host worker restarted | 1.621 s | 8.371 s |
| Viewer restarted | 1.347 s | 2.388 s |
| Both restarted | 1.342 s | 2.389 s |

In the dual and host trials the original web session submitted a replacement
offer around 11.7 s on the source clock. A viewer reboot obtained a fresh
offer much earlier. The timings include failure detection, discovery,
reconnection, keyframe wait and playout. No attempt was made to force the
reference to reset its session on a fixed schedule.

| Steady link | Source Hz | NearRTC FPS | TailRTC + web FPS | P95 age ms, Near / Tail | Source SSIM |
|---|---:|---:|---:|---:|---:|
| 3 | 60 | 49.14 | 53.32 | 211.1 / 199.2 | 0.762 |
| 6 | 60 | 45.45 | 54.59 | 318.8 / 196.4 | 0.836 |
| 6 | 30 | 28.82 | 29.59 | 219.2 / 207.8 | 0.859 |
| 6 | 15 | 14.27 | 15.0 | 213.3 / 217.2 | 0.877 |
| 12 | 60 | 42.18 | 51.55 | 278.5 / 200.2 | 0.903 |
| 12 (repeat) | 60 | 48.5 | 51.95 | 186.7 / 219.1 | 0.903 |
| 18 | 60 | 48.32 | 51.95 | 199.8 / 364.1 | 0.936 |

At 6 Mbps, lowering the target to 30 Hz improved matched-frame fidelity and
left both viewers close to target. The result varies by scene. At that
setting the UI scored 0.927 SSIM and foliage 0.712. For document work keep
the native resolution and test 30 Hz first. At 3 Mbps even 15 Hz scored only
0.814 overall. Test lower resolution or a more efficient codec before
promising fine detail at that rate. These are starting points for tuning.
SSIM is not a text-readability guarantee.

At 18 Mbps NearRTC's P95 age for visible pictures was lower, yet its longest
gap measured 613 ms versus 236 ms. A viewer can display young pictures
while still stalling. The next profiling targets are socket loss, stalls
at the Python-to-browser bridge, incomplete-frame discard and time to
the next IDR. These traces alone do not attribute the stalls to one layer.

The first NearRTC 12 Mbps run had 30.2 ms P95 source lateness. We kept the
result and ran a second pair in reverse order. Source lateness dropped to
1.2 ms and NearRTC rose to 48.5 FPS, still below 51.95 FPS. A lightweight CLI restart
check briefly overlapped the first 6 Mbps NearRTC 60 Hz run. Host load
was not isolated. The published series excludes development runs.

## What ran

* Linux, four CPU cores of quota, no hardware codecs, Chromium 156.0.8078.79,
  FFmpeg 7.1.5, Python 3.12. Each side ran separately for one 22 s cycle.
  The code, UI, animated sphere and foliage scenes come from the pinned
  [rd-bench workload](https://github.com/LewisOrton/remote-desktop-benchmark/tree/b6200eeb2aa10ffc5d8b37a529b6a8e7a0971fdd).
  We read its 36 barcode cells from the original-size video in Chromium video
  frame callbacks, verifying the sync bits and CRC-8. Both videos decode at
  2560×1440, with CSS previews at 768×432. This estimates presentation on a
  headless browser. It excludes screen capture, encoder delay, physical scanout
  and input latency.
* A shared Annex B H.264 stream uses baseline x264 ultrafast, zero-latency
  tuning, no B frames and a fixed one-second GOP. No side can insert
  additional IDRs or change the encoder bitrate during a run. Each pair
  must match the source SHA-256, frame rate, duration, event and capacity.
  Each encoder targets 80% of the configured link rate with a 125 ms VBV.
  Actual averages vary by scene. The 30 and 15 Hz sources select every
  second or fourth input frame, retaining its original barcode and timing.
* Both media paths use UDP, the same bidirectional FIFO model with 120.35 ms
  added each way, IPv4 and UDP overhead and equal per-direction capacity.
  Both viewer legs use a real loopback coturn allocation over TCP. No random
  loss, jitter or buffer limit is injected. CPU scheduling, kernel drops and
  browser buffering can still affect results. The local TURN/TCP hop is
  outside the imposed UDP delay, so this does not exercise TCP loss over a WAN.
* TailRemote uses the pinned [TailRTC C transport](https://github.com/LewisOrton/tailremote/tree/aeb64bb4d9c464598ba08d858b5579ca5a609117/tailrtc)
  in a separate process with the original web session and a simulated offer
  API. NearRTC uses the Rust video workers with a Python supervisor, an aioice
  TURN adapter, authenticated frame decryption and a Playwright bridge to
  WebCodecs. The extra copies on this path may affect presentation. The test
  isolates each stack with identical input bytes. It bypasses normal capture,
  dynamic encoding, audio, clipboard, file transfer and interactive input.
* Recovery trials cut both directions from 4.1 to 4.9 s. Traffic entering
  the impairment queue during the cut is dropped. The directory and offer
  services are unavailable during the cut and each request costs one modeled
  RTT online. For dual migration, both old proxy sockets close. New peer
  addresses move from 127.0.0.1 to 127.0.0.2 and 127.0.0.3. NearRTC advertises
  each new mapping through the directory, and the reference receives the new
  host candidate through a fresh offer. Both pages get an online event.
  These are simulated public endpoints with known local mappings.
* A host restart terminates the native sender process. A viewer restart
  closes and relaunches Chromium. NearRTC also kills the Rust viewer and
  recreates the TURN allocation. The harness and signaling services survive.
  Separate low-resolution CLI tests terminate both supervisors, including one
  restart that changes both IPs and restarts the directory. Actual UI login,
  network acquisition and OS startup times are outside these measurements.
* Recovery counts time from 4.9 s to the first of three fresh advancing
  frame IDs within 200 ms. Input submitted before restoration is excluded.
  An empty recovery field denotes a steady run. DNF means no qualifying
  recovery. The FPS column divides unique pictures by the full 22 s input
  duration including outages and counts late arrivals during drain. Age is
  callback time minus actual encoded-frame submission time. Long gaps must
  be read alongside age because no age observations exist during a freeze.
  SSIM uses all YUV planes of the local decoded source against matched input
  frames before transport. It measures spatial fidelity only.
* One initial dual-move pair was discarded after a queued TURN reply tried
  to use a closed socket. The harness now ignores that late reply. Both
  sides were rerun. The scorer rejects tracebacks, missing pairs, mismatched
  streams, browser errors, incorrect addresses and reordered displays.

## Tuning a remote desktop

* For small text, preserve native resolution, prioritize changed text and
  cursor regions and refresh static content at high quality after motion.
  A local cursor can stay responsive as screen FPS falls. Send input on
  a separate prioritized channel with a bounded queue.
* For fast scrolling or video, test reducing resolution before cutting
  frame rate aggressively. Validate text legibility separately. HEVC or AV1
  may improve quality per bit when hardware support and decode delay permit.
  No alternative codec was used in this comparison.
* TailRemote's [Data Saver](https://github.com/LewisOrton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/web/app.js#L102-L108)
  targets 30 Hz and 3 Mbps with [size limits](https://github.com/LewisOrton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/web/display-mode.js#L105-L131)
  of up to 1920×1080 in landscape. Its [Linux host](https://github.com/LewisOrton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/linux/src/host/tr_host_media.c#L72-L139)
  adjusts encoder bitrate on feedback. The fixed-resolution 3 Mbps trial
  here should not be interpreted as a measurement of that product preset.

## Next failures to test

| Situation | Observable pass condition |
|---|---|
| Handoff while holding Ctrl or dragging | Release pressed keys and buttons on session loss. Never replay an old click after reconnect. |
| Reverse path alone fails | Measure input echo and distinguish a frozen control plane from healthy forward video. |
| Capacity drops while copying a file | Bound input latency and frame age, throttle bulk traffic first and avoid oscillation on recovery. |
| Cellular NAT, IPv6 change or captive portal | Identify unreachable peers and expire stale candidates. Measure direct recovery separately from any relay fallback. |
| Sleep, screen lock, permission revocation | Resume only for authorized users. Avoid stale screenshots and verify capture permissions again. |
| Monitor hotplug, rotation or mixed DPI | Recalculate coordinates and verify clicks in every screen corner after renegotiation. |
| Hardware decoder reset or device overheating | Restore a decodable keyframe, log fallback time, monitor frame pacing, power and audio sync. |
| Long-running sessions | Check memory, key rotation, directory loss and reconnection through the worker frame limit. |

## Reproduce

Use the [video setup](README.md#reproduce-from-the-repository-root) through
generation of the 22 s 2560×1440 I420 source. Use an isolated lab with coturn,
OpenSSL development headers and the pinned clean TailRemote checkout. Set
TURN_SERVER and TURN_LIB when using a private coturn install. Do not run
the paired trials in parallel.

```bash
set -e
cargo build --release --locked --manifest-path crates/Cargo.toml --bin neartc-video
d="$work/qhd"
python -B "$lab/quality.py" "$work/in.yuv" "$d"
mkdir "$d/runs"
for name in both_18_60_n steady_18_60_t steady_6_60_n steady_3_60_t steady_12_60_n \
            dual_18_60_t host_18_60_n viewer_18_60_t steady_6_30_n steady_6_15_t steady_12_60_t; do
  IFS=_ read -r profile mbps fps first <<< "$name"
  order="near tail"
  if [[ "$first" == t ]]; then order="tail near"; fi
  for kind in $order; do
    file="$d/runs/${name}_$kind"
    python -B "$lab/qhd.py" "$work/tail" "$d" "$file.json" --view legacy --case "$profile" \
      --mbps "$mbps" --fps "$fps" --kind "$kind" >"$file.log" 2>&1
  done
done
python -B "$lab/score_qhd.py" "$d"/runs/*.json > "$d/qhd-results.csv"
python -B "$lab/qhd_report.py" "$d" "$d/qhd-report.html"
python -B "$lab/check_restarts.py"
```
