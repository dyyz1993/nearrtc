# Roadmap

## V0.1 — Multipath research baseline
- [ ] Rust workspace and Linux x86-64 CI
- [ ] Path/session/traffic-class interfaces
- [ ] Direct-first / relay-fallback state machine
- [ ] Path telemetry: RTT, loss, jitter, estimated rate, queue
- [ ] Deterministic scheduler simulator
- [ ] 1/2/4/10 Relay fixtures
- [ ] Network impairment profiles and run manifest
- [ ] Standard WebRTC browser interoperability baseline
- [ ] JSONL metrics and HTML benchmark report
- [ ] Isolated Rattle proof-of-concept

## V0.2 — Working multipath data plane
- [ ] Path probing and authenticated relay sessions
- [ ] Packet sequencing, deduplication, bounded reordering
- [ ] Congestion-aware multipath pacing
- [ ] Failure detection and migration
- [ ] Compare active/standby, striping and selective replication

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
