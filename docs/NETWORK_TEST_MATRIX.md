# Network Test Matrix

Run impairment only in an isolated Linux network namespace or VM. RTT is round-trip target; configure roughly half the delay per direction and verify measured RTT.

| ID | RTT | Jitter | Loss | Rate | Purpose |
|---|---:|---:|---:|---:|---|
| N00 | 20ms | 0ms | 0% | 100Mbps | clean |
| N01 | 50ms | 10ms | 1% | 35Mbps | ordinary |
| N02 | 100ms | 20ms | 5% | 35Mbps | moderate |
| N03 | 200ms | 50ms | 15% | 8Mbps | severe |
| N04 | 400ms | 100ms | 20% | 8Mbps | extreme |
| N05 | 50→400ms | variable | 0→20% | 35→8Mbps | step change |
| N06 | 200ms | 50ms | burst loss | 8Mbps | burst loss |
| N07 | asymmetric | asymmetric | asymmetric | asymmetric | uplink/downlink mismatch |

## Relay matrix
M01 Direct healthy + 1 Relay; M02 + 2; M03 + 4; M04 + 10; M05 Direct disabled + 10; M06 Direct recovers + 10; M07 Direct intermittent + 10; M08 heterogeneous 10; M09 shared-bottleneck 10; M10 asymmetric bidirectional 10.

## Traffic
Control-only, audio-like constant rate, variable-bitrate video, keyframe burst, bulk competing with realtime, rapid screen scrolling, idle-to-burst, simultaneous bidirectional traffic.

## Algorithms
Compare active/standby, striping, selective replication and hybrid using identical traces, topology, impairment seed and offered load.

Smoke: 1 run. Engineering comparison: at least 10 runs/scenario. Release candidate: at least 30 runs for critical scenarios. Report median, P95 and confidence intervals where meaningful.

Record NIC offloads, CPU governor/pinning, kernel, MTU, qdisc, VM/container overhead and host load.
