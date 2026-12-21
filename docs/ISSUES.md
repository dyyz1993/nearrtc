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
9. [~] Active/standby baseline.
   The Direct-first policy is the baseline; no side-by-side comparison yet.
10. [ ] Striping experiment.
11. [ ] Selective replication experiment.
12. [x] Shared-bottleneck test.
    Group capacity is the max of its members, never the sum.

## P1 — Interoperability and measurement
13. [ ] Select/document WebRTC stack and gateway boundary.
14. [ ] Chromium WebRTC smoke test.
15. [ ] Relay fallback interoperability scenario.
16. [~] tc netem profiles N00–N07.
    Profiles and scripts exist; measured RTT is not verified on a netem host.
17. [ ] Packet trace replay.
18. [~] Metrics aggregation and HTML report.
    `summary.json` and a tables-only `report.html` come from one event stream; the benchmark report is not done.
19. [ ] Repeated-run comparison and confidence intervals.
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
28. [ ] Parser fuzzing/resource limits.
29. [ ] Threat model and dependency license inventory.
