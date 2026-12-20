# NearRTC V0.1 Technical Specification

## Scope
Linux x86-64, bidirectional sessions, up to 10 Relay paths. Objective: reproducible multipath scheduling and a documented standard WebRTC interoperability boundary.

## Implementation
- Rust stable production baseline.
- Keep async runtime/socket backend behind interfaces until benchmarked.
- Linux UDP initially; isolate platform-specific code.
- Established WebRTC implementation for browser compatibility.
- Rattle is separate, experimental and not required for production builds.
- No custom cryptography.

## Path metrics
ID, kind (Direct/Relay), state (probing/healthy/degraded/failed/draining), RTT P50/P95, jitter P95, loss, reorder rate, estimated rate, send queue bytes, last-ACK age, shared-bottleneck group, sample timestamp and confidence. Missing values are not zero.

## Scheduler requirements
- Direct plus up to 10 Relay paths.
- Session-level congestion budget.
- No new traffic on failed or stale paths.
- Respect traffic class and packet deadline.
- Bound reordering and duplicate delivery.
- Hysteresis to avoid path flapping.
- Account for shared bottlenecks; do not naïvely sum path estimates.
- Deterministic decisions for identical inputs/configuration/seed.
- Reason code for every decision.

Traffic classes: control, audio, video_key, video_delta, bulk.

## Browser interoperability
Complete a real browser session using standard WebRTC negotiation and security. Document whether the browser connects to a WebRTC gateway or compatible endpoint. Do not claim browser support for a proprietary wire protocol.

## Security
Peer/relay authentication, encryption in transit, replay protection, bounded packet sizes, rate-limited handshakes, parser fuzzing, resource limits and metadata threat model are required before production. Treat relays as untrusted infrastructure.

## Observability
Record commit/build/compiler, CPU/kernel/NIC/offloads, topology, impairment settings and seed, per-path metrics, scheduler decisions, packet events, CPU/memory/bytes, browser/codec/resolution/FPS metadata.

Artifacts: manifest.json, metrics.jsonl, events.jsonl, summary.json, report.html. Use monotonic time for durations and UTC wall time for correlation.
