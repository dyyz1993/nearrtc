# V0.1 Acceptance Criteria

## Build
- [ ] Workspace tests pass on Linux x86-64 CI.
- [ ] Formatting check passes.
- [ ] Build metadata and commit SHA included in run manifest.
- [ ] Scenarios reproducible from checked-in config.
- [ ] No test mutates host default interface.

## Multipath
- [ ] Configure 1, 2, 4 and 10 Relay paths.
- [ ] Healthy Direct preferred when policy permits.
- [ ] Failed/stale paths stop receiving new traffic within configured bound.
- [ ] Relay takeover works with Direct disabled.
- [ ] Direct recovery uses hysteresis and avoids flapping.
- [ ] Duplicate packets never delivered twice.
- [ ] Reorder buffer remains bounded.
- [ ] Shared-bottleneck test does not naïvely sum estimates.
- [ ] Test both directions independently and simultaneously.

## Browser interoperability
- [ ] Real Chromium browser completes standard WebRTC negotiation.
- [ ] DTLS-SRTP media and/or SCTP DataChannel works through documented topology.
- [ ] ICE/connectivity states observable.
- [ ] Relay fallback demonstrated.
- [ ] Report distinguishes WebRTC leg from proprietary overlay leg.

## Network and reports
- [ ] N00–N07 and M01–M10 execute in isolated namespaces/VMs.
- [ ] Measured RTT checked against target tolerance.
- [ ] Random and burst loss tested separately.
- [ ] Per-path RTT P50/P95, jitter, loss, rate and queue recorded.
- [ ] Total ingress/egress bytes and path transitions recorded.
- [ ] Media runs record first-motion, E2E latency, FPS and resolution recovery.
- [ ] JSON artifacts and HTML report derive from same raw data.

## Rattle
- [ ] Not required to build production artifacts.
- [ ] Pure scheduler/state-machine experiment shares fixtures with Rust.
- [ ] Proof assumptions and unproved boundaries documented.
- [ ] Compiler version and CPU feature assumptions recorded.

Production gate: authentication, encryption, replay protection, parser fuzzing, resource limits, dependency/license review and threat model are mandatory. V0.1 is a research baseline, not production certification.
