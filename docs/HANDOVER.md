# Handover

Snapshot on 2026-12-27. `main` is at `b593106` (merge of #17). Later work is in open pull requests and is not on `main` yet. Autonomous development on this host is stopped.

## Open pull requests

Each of these was mergeable against the `main` of this snapshot, and the checks that had reported were green. They were left open. Several of them edit `ROADMAP.md` and `docs/ISSUES.md`, so merging one can make the next one conflict. Rebase the rest after each merge.

| PR | Branch | What it adds | Base |
| --- | --- | --- | --- |
| [#18](https://github.com/dyyz1993/nearrtc/pull/18) | `cursor/rattle-bootstrap-6fef` | Records the Rattle compiler bootstrap on this host | `main` |
| [#19](https://github.com/dyyz1993/nearrtc/pull/19) | `cursor/v01-cross-host-6fef` | WebRTC negotiation across two network namespaces | `main` |
| [#20](https://github.com/dyyz1993/nearrtc/pull/20) | `cursor/v02-path-probe-6fef` | Loopback UDP path probing and health estimation | `main` |
| [#21](https://github.com/dyyz1993/nearrtc/pull/21) | `cursor/v02-authenticated-relay-6fef` | Relay selection gated on time-limited TURN credentials | `main` |
| [#22](https://github.com/dyyz1993/nearrtc/pull/22) | `cursor/v02-failure-migration-6fef` | Per-class migration after a Direct failure | #20 |

#22 is stacked on #20. Merge #20 before #22, or retarget #22 after #20 lands.

## What each open change contains

**#18 Rattle.** `./bootstrap.sh` was run out of tree against pinned commit `3237c1496bb7566637d2bacf51c67d8c984d4e56`, from 2026-12-22 05:35 UTC to 09:51 UTC. Stages 4 and 5 matched. Binary SHA-256 `f33002fbf311d44a0c1d4df229dbcbed5bdb06e401a992fb12f615fdc35747e0`. No proof was attempted. Details are in `rattle/UPSTREAM.md` on that branch. `main` still says the compiler build was not attempted.

**#19 Cross-namespace WebRTC.** `web-rtc/cross-host.sh` puts two headless Chrome peers in `nearrtc-xa` and `nearrtc-xb`, joined by a veth pair, and completes offer/answer plus a DataChannel probe. This is two namespaces on one host, not two physical machines.

**#20 Path probing.** `nearrtc-scheduler::probe` schedules probes and estimates RTT, loss, and staleness. `neartc-probe` drives that over loopback UDP. CI smokes a clean path and a path that never answers.

**#21 Authenticated relay.** `RelayAuth` and `RelayGate` keep an unauthenticated, rejected, or expired relay out of selection. `network-lab/turn/relay-auth.sh` checks coturn TURN REST credentials: a valid credential opens a relay DataChannel, and 401, expired, and tampered credentials fail ICE.

**#22 Failure migration.** `MigrationTracker` records one migration per traffic class when the direct-first policy changes that class's primary. `neartc-migrate` probes Direct and Relay together. `network-lab/scripts/run_migration_lab.py` drops the Direct for 1500 ms and requires every class to move to the Relay and back only after the recovery hysteresis. On 2026-12-27 one local run passed all 12 checks: failover at 1107 ms, return at 5223 ms. Event schema v2 adds `migration`.

## How to re-run the local labs

From the branch that contains the script:

```
# #20
cargo run --manifest-path crates/Cargo.toml --locked -p nearrtc-netlab --bin neartc-probe -- --count 200 --interval-ms 20

# #21
network-lab/turn/relay-auth.sh

# #22
python3 network-lab/scripts/run_migration_lab.py

# #19, needs root for network namespaces
sudo bash web-rtc/cross-host.sh
```

Rust checks used on these branches:

```
cargo fmt --manifest-path crates/Cargo.toml --all -- --check
cargo test --manifest-path crates/Cargo.toml --workspace --locked
```

## Still open on the roadmap

These are unchecked on `main`, and the open pull requests do not close them:

- `sch_netem` is not built into this kernel (`# CONFIG_NET_SCH_NETEM is not set`). Userspace impairment is what the labs above use. A netem profile run and a report built from those runs still need a kernel that has `sch_netem`.
- Two physical hosts. The cross-namespace WebRTC run is the local stand-in.
- Congestion-aware multipath pacing.
- A physical-network write-up comparing active/standby, striping, and selective replication.
- V0.3 media adaptation: WebRTC media, congestion feedback, resolution changes, FEC versus retransmission.
- A Rattle proof. The compiler bootstrap is recorded on #18; the proof itself was not attempted.
- Later items: ARM64, macOS, Rattle ARM64, independent security review.

## Suggested order

1. Review and merge #18, #19, #20, and #21, rebasing `ROADMAP.md` and `docs/ISSUES.md` when a merge conflicts.
2. Merge #22 after #20.
3. Continue with congestion-aware pacing only after those land, or rebase that work onto the merged result.
