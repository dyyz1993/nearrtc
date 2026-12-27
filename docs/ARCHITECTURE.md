# Architecture

```text
Browser -- Standard WebRTC -- WebRTC Edge / Adapter
                                  |
                         Session Controller
                                  |
                         Multipath Controller
                         /       |        \
                     Direct   Relay 1 ... Relay 10
                                  |
                              Remote peer
```

Browser WebRTC semantics and the multipath overlay are separate boundaries. A browser cannot speak a proprietary multipath wire protocol merely because an SDK exposes a WebRTC-like API.

## Components
- **Session controller:** lifecycle, negotiation, peer capabilities.
- **Path manager:** Direct/Relay state and telemetry.
- **Scheduler:** path selection by traffic class and packet deadline.
- **Reliability:** sequence numbers, deduplication, bounded reordering, retransmission.
- **Congestion/pacer:** session-level budget and per-path pacing; account for shared bottlenecks.
- **WebRTC adapter:** established standards-compliant stack for ICE, DTLS-SRTP, RTP/RTCP and SCTP/DataChannel.
- **Rattle:** pure deterministic algorithm experiments; not in production packet path.

## Direct-first policy
1. Probe Direct and eligible Relay paths.
2. Prefer healthy Direct when policy permits.
3. Keep Relay candidates warm where practical.
4. On degradation, migrate eligible traffic by class.
5. Continue probing Direct.
6. Return to Direct after a stability window and hysteresis.
7. Log timestamp, trigger, old/new path and decision reason.

Avoid route flapping using smoothed estimates, confidence, dwell time and hysteresis.

The loopback counterpart of this chain is `neartc-migrate`: probe loss or silence fails the Direct in the health tracker, the policy falls back to the Relay, and `MigrationTracker` records one migration per traffic class. Traffic returns to the Direct only after the recovery hysteresis. The measured run is `network-lab/scripts/run_migration_lab.py`.

## Modes to compare
- active_standby
- striping
- selective_replication
- hybrid

Benchmark all modes under identical traces before selecting a production default.
