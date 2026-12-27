# NearRTC

A multipath-first, low-latency real-time transport engine for Nearo.

**V0.1:** Public; Linux x86-64; bidirectional; Direct-first; up to 10 Relay paths; standard WebRTC browser interoperability; multipath scheduling first.

> Research scaffold only. Not a production-ready RTC engine. Rust is the production baseline; Rattle is an isolated verification experiment, not a production dependency.

## Decisions
- Rust stable on Linux x86-64 for production baseline.
- Rattle isolated for pure algorithm verification.
- Established WebRTC stack for browser interoperability.
- Direct preferred; Relay fallback; up to 10 Relay paths.
- Compare active/standby, striping, selective replication and hybrid.
- Never naïvely sum path bandwidth estimates; paths may share bottlenecks.

A proprietary multipath overlay is not automatically browser WebRTC. Document whether browsers connect to a WebRTC gateway or compatible endpoint. Do not claim transparent browser multipath until tested.

## Layout
- `docs/`: architecture, protocol, network matrix, acceptance, and the [handover](docs/HANDOVER.md) for work still in open pull requests
- `crates/`: Rust workspace
- `rattle/`: isolated verification track
- `network-lab/`: reproducible Linux impairment scenarios and the local TURN relay lab
- `web-rtc/`: Chromium WebRTC interoperability probe
- `.github/workflows/`: CI

## Quick start
```bash
cargo test --manifest-path crates/Cargo.toml --workspace
cargo fmt --manifest-path crates/Cargo.toml --all -- --check
bash network-lab/scripts/check-host.sh
python3 network-lab/scripts/run_adaptive_matrix.py
```
Network impairment tests require an isolated namespace or VM; never run against a production interface.

See [ROADMAP](ROADMAP.md), [technical specification](docs/TECHNICAL_SPEC.md), [network matrix](docs/NETWORK_TEST_MATRIX.md), [acceptance](docs/ACCEPTANCE.md).

See [adaptive policy](docs/ADAPTIVE_POLICY.md) and the generated [adaptive report](reports/adaptive-policy-report.html). Run `python3 network-lab/scripts/run_adaptive_matrix.py` for the seven-scenario UDP test.


See [execution runbook](docs/EXECUTION_RUNBOOK.md), [acceptance checklist](docs/ACCEPTANCE_CHECKLIST.md) and [campaign manifest](network-lab/scenarios/adaptive-campaign.json). GLN 5.3 Flash can repeat the checked-in campaign command while GLN 5.4 reviews the resulting artifacts.

For deterministic threshold coverage, add `--include-sweep` to the campaign command. It runs model sweeps across loss, RTT and capacity values and marks infeasible low-capacity cases as `BOUNDARY` instead of hiding them.
