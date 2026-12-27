# Initial Issues

Suggested labels: p0, p1, architecture, network-lab, multipath, interop, rattle, benchmark, security.

## P0 — Bootstrap
1. [x] Rust workspace and Linux x86-64 CI.
2. [x] Shared path/session/traffic-class data model.
3. [x] Run manifest and JSONL event schema.
4. [~] Isolated network namespace setup/cleanup scripts.
   `lab.sh up` created `nearrtc-a`/`nearrtc-b` and ping across the veth pair succeeded. `sch_netem` is still unavailable, so `lab.sh apply` cannot run on this kernel.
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
13. [x] Select/document WebRTC stack and gateway boundary.
    V0.1 uses Chromium's standard WebRTC stack and no media gateway. Browsers negotiate peer-to-peer; the NearRTC multipath overlay stays outside the browser. See `docs/GATEWAY_BOUNDARY.md`.
14. [x] Chromium WebRTC smoke test.
    `web-rtc/smoke.sh` runs in CI and asserts ICE, DTLS, SCTP and DataChannel.
15. [x] Relay fallback interoperability scenario.
    `network-lab/turn/relay-fallback.sh` starts local coturn, forces `iceTransportPolicy=relay`, and checks a `relay` candidate pair plus DataChannel.
16. [~] tc netem profiles N00–N07.
    `network-lab/scripts/run_measured_profiles.py` measured N00–N04 and N06 on a real userspace UDP path. `sch_netem` is still missing, so the tc profiles themselves remain unverified.
17. [x] Packet trace replay.
    `neartc-replay` validates and replays a recorded `events.jsonl`.
18. [x] Metrics aggregation and HTML report.
    `summary.json`, `report.html`, and the 240-cell `bench.json` / `bench.html`.
19. [x] Repeated-run comparison and confidence intervals.
    Median, P50, P95 and confidence intervals across repeated runs.
20. [x] Screen-scroll/variable-bitrate workload.
    `workload.rs` generates constant-rate, variable-bitrate, screen-scroll and idle-to-burst streams from `network-lab/scenarios/workloads.json`; `neartc-bench --workload` folds them onto the matrix.

## P1 — Rattle
21. [x] Pin upstream Rattle commit and license.
    `rattle/UPSTREAM.md` pins `3237c1496bb7566637d2bacf51c67d8c984d4e56`, Apache-2.0, with the upstream warnings quoted.
22. [~] Verify compiler build and CPU requirements.
    The pinned tree was fetched. This host has x86-64 AVX2, 4 cores and 15 GiB RAM; upstream bootstrap asks for 32 GiB and 4–6 hours, and Bazel is not installed. See `rattle/STATUS.md`.
23. [x] Pure scheduler model and shared golden fixtures.
    `rattle/fixtures/` plus `crates/nearrtc-scheduler/tests/rattle_golden.rs`, which checks the fixtures against the real scheduler.
24. [x] Document proof assumptions and trusted computing base.
    `rattle/ASSUMPTIONS.md` separates what a proof covers from what stays trusted and what is not proved.

## P2 — Reliability/security
25. [x] Packet sequencing and deduplication.
26. [x] Bounded reorder buffer.
27. [x] Deadline-aware retransmission.
    `neartc-udp` sends sequenced datagrams over localhost UDP, reorders them in `RecvBuffer`, and retransmits a dropped packet only while `DeadlineRtx` says the deadline still allows it.
28. [x] Parser fuzzing/resource limits.
    `json.rs` caps input bytes, nesting, string length, container entries and total values with typed offset errors; `tests/json_fuzz.rs` runs a deterministic fuzz suite in CI across several seeds.
29. [x] Threat model and dependency license inventory.
    `docs/SECURITY.md` records the trust model, replay/ordering threats, resource caps, explicit non-goals and the dependency inventory.

## P1 — Path probing (V0.2)
30. [x] Deterministic probe scheduler and estimator over real loopback UDP.
    `nearrtc-scheduler::probe` schedules per-path probes (faster while a path is unconfirmed, steady once it answers, bounded exponential backoff once it stops answering) and folds replies and timeouts into a bounded window that produces RTT P50/P95, loss in ppm and ack age; `neartc-probe` drives it against a loopback UDP echo server. Impairment is a sender-side withhold (`--drop-every N`, `--drop-all`) — not `sch_netem` and not a second host. Loss drives the health state machine to degraded/failed and silence fails the path with `sample_stale_failed` within `stale_after_ms`.
31. [x] Failure detection and per-class migration over two loopback UDP paths.
    `nearrtc-scheduler::migration` records one migration per traffic class when `DirectFirstPolicy` changes that class's primary. `neartc-migrate` probes a Direct and a Relay endpoint at once; `network-lab/scripts/run_migration_lab.py` puts a deterministic outage on the Direct proxy and checks that every class moves to the Relay once, then returns only after the Direct recovery hysteresis. Event schema v2 adds the `migration` kind. This is userspace UDP on one host: not `sch_netem`, and not a second machine.
