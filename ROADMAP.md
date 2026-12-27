# Roadmap

## V0.1 — Multipath research baseline
- [x] Rust workspace and Linux x86-64 CI
- [x] Path/session/traffic-class interfaces
- [x] Direct-first / relay-fallback state machine
- [x] Path telemetry: RTT, loss, jitter, estimated rate, queue
- [x] Deterministic scheduler simulator
- [x] 1/2/4/10 Relay fixtures
- [ ] Network impairment profiles and run manifest
  - [x] Run manifest and JSONL event schema
  - [x] Isolated netns scripts for N00–N07, including a live veth ping on this host
  - [x] User-space impairment profiles N00–N07 with delay, jitter, random/burst loss, rate cap, step changes
  - [ ] Verified on a host with `sch_netem`
- [ ] Standard WebRTC browser interoperability baseline
  - [x] Headless Chromium offer/answer, trickle ICE, DTLS/SRTP-SCTP and DataChannel probe, enforced in CI
  - [x] Relay/TURN leg through a local coturn (`iceTransportPolicy=relay`)
  - [ ] Cross-host negotiation
- [ ] JSONL metrics and HTML benchmark report
  - [x] JSONL event stream and `summary.json` + tables-only `report.html`
  - [x] Benchmark matrix report: 10 fixtures × 8 profiles × 3 modes, `bench.json` + `bench.html`
  - [x] Measured userspace profile report (`run_measured_profiles.py`)
  - [ ] Report built from `sch_netem` runs
- [ ] Isolated Rattle proof-of-concept
  - [x] Upstream commit and license pinned, assumptions and trusted base documented
  - [x] Golden scheduler fixtures shared with the Rust implementation and checked by a test
  - [ ] Rattle compiler built and a proof attempted (blocked: unmaintained research preview, no toolchain here)

## V0.2 — Working multipath data plane
- [ ] Path probing and authenticated relay sessions
  - [x] Relay lease state machine (`RelayAuth`) and per-relay authorization gate (`RelayGate`), fail-closed and driven by an injected clock
  - [x] Authenticated relay lab: coturn TURN REST credentials; valid credential opens a relay DataChannel, 401/expired/tampered fail ICE within 8 s (`network-lab/turn/relay-auth.sh`)
  - [ ] Path probing
- [ ] Packet sequencing, deduplication, bounded reordering
  - [x] Pure-logic reliability layer (sequencing, dedup, bounded reorder, deadline drop)
  - [x] Wired into a localhost UDP packet path (`neartc-udp`)
- [ ] Congestion-aware multipath pacing
- [ ] Failure detection and migration
- [ ] Compare active/standby, striping and selective replication
  - [x] All three modes implemented and benchmarked across the full matrix
  - [ ] Conclusions written up from a physical network run

## V0.3 — Media adaptation
- [ ] WebRTC media integration
- [ ] Congestion feedback and encoder adaptation
- [ ] Resolution downgrade/recovery measurements
- [ ] Evaluate FEC vs retransmission

## Later
- [ ] ARM64 production build using Rust
- [ ] macOS adapter
- [ ] Rattle ARM64 backend research
- [ ] Independent security review
