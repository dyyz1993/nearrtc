# Initial Issues

Suggested labels: p0, p1, architecture, network-lab, multipath, interop, rattle, benchmark, security.

## P0 — Bootstrap
1. [x] Rust workspace and Linux x86-64 CI.
2. [x] Shared path/session/traffic-class data model.
3. [x] Run manifest and JSONL event schema.
4. [~] Isolated network namespace setup/cleanup scripts.
   Scripts written and dry-run validated; not yet run on a host with `sch_netem`.
5. [x] Deterministic scheduler simulator.

## P0 — Multipath
6. [x] Path health state machine.
7. [x] Direct-first policy with hysteresis.
8. [x] 1/2/4/10 Relay topology fixtures.
9. [x] Active/standby baseline.
   Implemented as a scheduler mode and benchmarked across the full matrix.
10. [x] Striping experiment.
    Capacity-weighted distribution across usable paths, benchmarked.
11. [x] Selective replication experiment.
    Realtime classes replicated on two paths, bulk on one, benchmarked.
12. [x] Shared-bottleneck test.
    Group capacity is the max of its members, never the sum.

## P1 — Interoperability and measurement
13. [~] Select/document WebRTC stack and gateway boundary.
    The browser leg is standard WebRTC, proven with headless Chromium; the overlay boundary is documented in `web-rtc/README.md`. No gateway stack is selected yet.
14. [x] Chromium WebRTC smoke test.
    `web-rtc/smoke.sh` runs in CI and asserts ICE, DTLS, SCTP and DataChannel.
15. [ ] Relay fallback interoperability scenario.
16. [~] tc netem profiles N00–N07.
    Profiles and scripts exist, and the same profiles drive user-space impairment; measured RTT is not verified on a netem host.
17. [x] Packet trace replay.
    `neartc-replay` validates and replays a recorded `events.jsonl`.
18. [x] Metrics aggregation and HTML report.
    `summary.json`, `report.html`, and the 240-cell `bench.json` / `bench.html`.
19. [x] Repeated-run comparison and confidence intervals.
    Median, P50, P95 and confidence intervals across repeated runs.
20. [ ] Screen-scroll/variable-bitrate workload.

## P1 — Rattle
21. [ ] Pin upstream Rattle commit and license.
22. [ ] Verify compiler build and CPU requirements.
23. [ ] Pure scheduler model and shared golden fixtures.
24. [ ] Document proof assumptions and trusted computing base.

## P2 — Reliability/security
25. [x] Packet sequencing and deduplication.
26. [x] Bounded reorder buffer.
27. [~] Deadline-aware retransmission.
    Expired packets are dropped; retransmission itself is not implemented.
28. [x] Parser fuzzing/resource limits.
    `json.rs` caps input bytes, nesting, string length, container entries and total values with typed offset errors; `tests/json_fuzz.rs` runs a deterministic fuzz suite in CI across several seeds.
29. [x] Threat model and dependency license inventory.
    `docs/SECURITY.md` records the trust model, replay/ordering threats, resource caps, explicit non-goals and the dependency inventory.
