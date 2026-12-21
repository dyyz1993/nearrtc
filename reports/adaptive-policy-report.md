# NearRTC Adaptive Policy Test Report

Generated: `2026-12-21T01:43:55.243263+00:00`

## Scope

This run used real localhost UDP sockets and a deterministic user-space impairment proxy. Each scenario targeted 20% packet loss and 200ms RTT. The run is a transport-policy and packet-path validation, not a measurement of physical WiFi, carrier, P2P radio or relay hardware.

## Results

| Environment | Measured loss | Measured RTT | Decision | Total bitrate | FEC | Checks |
|---|---:|---:|---|---:|---:|---|
| WiFi / 家庭带宽 | 21.75% | 201.2 ms | 2K / 30 | 29.3 Mbps | 154% | PASS |
| WiFi / 手机热点 | 17.92% | 200.8 ms | 720p / 60 | 13.7 Mbps | 161% | PASS |
| 局域网 / 真实同网段 | 20.42% | 201.8 ms | 4K / 原画 / 30 | 62.9 Mbps | 150% | PASS |
| 局域网 / Overlay 组网 | 21.08% | 203.3 ms | 2K / 30 | 29.9 Mbps | 158% | PASS |
| P2P / WiFi 直连 | 20.17% | 200.4 ms | 2K / 60 | 48.2 Mbps | 155% | PASS |
| 中继 / WiFi 出口 | 18.50% | 204.3 ms | 1080p / 30 | 17.3 Mbps | 175% | PASS |
| 中继 / 蜂窝出口 | 21.92% | 198.4 ms | 720p / 30 | 8.9 Mbps | 184% | PASS |

All seven scenarios kept the 30 FPS floor, stayed within the calculated effective budget and kept `zero_wait=true`.

## Main observations

- Home WiFi selected 2K at 30 FPS because the 35 Mbps user budget was consumed by high-loss FEC.
- P2P WiFi selected 2K at 60 FPS because its budget allowed the additional redundancy.
- The real LAN stress case selected original resolution at 30 FPS under the 100 Mbps budget.
- WiFi relay selected 1080p at 30 FPS and cellular relay selected 720p at 30 FPS because relay budgets are deliberately conservative.
- FEC increased to roughly 150–184% because the controller uses a confidence upper bound and burstiness penalty.

## Mathematical components

- 95% Wilson upper confidence bound for loss.
- EWMA interface for live-window smoothing.
- Piecewise FEC allocation with burst and relay penalties.
- Binomial-tail estimate for coded-frame failure.
- Deadline-first quality selection with a 30 FPS floor.
- Expired-frame dropping and zero-wait queue policy.

## 3D decision

3D is not required for the algorithm. The controller is a numerical state machine. A 3D view can be added later as an observability layer for paths, budget, loss and quality, but it does not replace statistical estimation or physical network tests.

## Next physical test

Run the same script on a Linux host with network namespaces and `tc netem`, or on the actual WiFi/P2P/cellular relay devices. Record the kernel, NIC, MTU, qdisc, offloads, CPU load and whether paths share a bottleneck.
