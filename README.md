# NearRTC

A multipath-first, low-latency real-time transport engine for Nearo.

[中文交接文档 · 本地复测与多机测试](docs/VIDEO_HANDOFF_ZH.md) · [视频用法与现状（怎么跑、验到哪、还差什么）](docs/VIDEO_USAGE_ZH.md)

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
- `docs/`: architecture, protocol, network matrix, acceptance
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

See [feedback-driven rate control](docs/RATE_CONTROL.md) for the loopback UDP check,
the reproducible TailRTC controller comparison and its measurement limits.

See the [video lab](network-lab/video/README.md) for paired 1440p60 H.264
replays, upstream barcode results and a separate two-path UDP loopback test.

See [UDP roaming and video recovery](network-lab/video/ROAMING.md) for
the 360p30 Chromium comparison across peer changes and mobile outages.

See [adaptive encoding and displayed FPS](network-lab/video/MOTION.md) for the latest 1440p60 measurements.

See [1440p recovery and bandwidth measurements](network-lab/video/QHD.md)
for matched TURN/TCP trials, simultaneous endpoint moves and process restarts.

See [continuous desktop motion through blackouts](network-lab/video/REPLAY.md)
for the opt-in repair mode and paired 1080p30 measurements against TailRemote.

See [showing the newest action after a stall](network-lab/video/LATEST.md)
for the optional viewer policy, staggered loss protection and display tradeoffs.

See [ROADMAP](ROADMAP.md), [technical specification](docs/TECHNICAL_SPEC.md), [network matrix](docs/NETWORK_TEST_MATRIX.md), [acceptance](docs/ACCEPTANCE.md).

See [adaptive policy](docs/ADAPTIVE_POLICY.md) and the generated [adaptive report](reports/adaptive-policy-report.html). Run `python3 network-lab/scripts/run_adaptive_matrix.py` for the seven-scenario UDP test.


See [execution runbook](docs/EXECUTION_RUNBOOK.md), [acceptance checklist](docs/ACCEPTANCE_CHECKLIST.md) and [campaign manifest](network-lab/scenarios/adaptive-campaign.json). GLN 5.3 Flash can repeat the checked-in campaign command while GLN 5.4 reviews the resulting artifacts.

For deterministic threshold coverage, add `--include-sweep` to the campaign command. It runs model sweeps across loss, RTT and capacity values and marks infeasible low-capacity cases as `BOUNDARY` instead of hiding them.
