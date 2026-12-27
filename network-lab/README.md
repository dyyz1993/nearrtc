# nearrtc- network lab (Slice H)

A two-namespace Linux lab for reproducing the [network test matrix](../docs/NETWORK_TEST_MATRIX.md)
(N00-N07) with `tc netem`, so relay scheduling scenarios can be measured
against impaired paths without touching the host network.

Everything this lab creates is prefixed `nearrtc-`. The host stack —
default route, existing interfaces — is never configured.

## Topology

```
host namespace (read-only for this lab)
  +-- netns nearrtc-a : lo + nearrtc-a0  10.77.0.1/24
  |                        | (veth pair; tc netem qdiscs here)
  +-- netns nearrtc-b : lo + nearrtc-b0  10.77.0.2/24
```

Subnet override: `NEARRTC_SUBNET=10.78.0 lab.sh up`.

## Quickstart

```
network-lab/scripts/check-host.sh                     # tools + versions, changes nothing
network-lab/scripts/lab.sh --print all N01            # dry run: prints every command, no root needed
sudo network-lab/scripts/lab.sh all N01               # up -> apply -> verify -> down
```

Staged, when you want the lab to stay up between steps:

```
sudo network-lab/scripts/lab.sh up
sudo network-lab/scripts/lab.sh apply --phase 1 N05   # impair
sudo network-lab/scripts/lab.sh verify N05 --phase 1  # ping and compare against the matrix
sudo network-lab/scripts/lab.sh down
```

`apply` / `verify` accept `--local` to act on the single `nearrtc-*`
namespace the script itself runs in, instead of both.

## Safety rules

Enforced by `lib.sh` and re-checked by every script:

- **Root required** for anything that mutates (netns + tc need
  `CAP_NET_ADMIN`); dry runs are exempt.
- **Host context required**: scripts refuse to run inside any named
  network namespace, so they never mutate someone else's netns and never
  nest. The `--local` variants are the inverse: they refuse to run
  anywhere except inside a `nearrtc-*` namespace.
- **`nearrtc-` prefix only**: namespaces and interfaces are always
  `nearrtc-a`/`nearrtc-b`/`nearrtc-a0`/`nearrtc-b0` (IFNAMSIZ-safe).
- **The host default-route interface is never configured** — checked by
  name before every run, v4 and v6.
- **EXIT-trap cleanup**: `netns-up.sh` rolls back a failed bring-up,
  `netem-apply.sh` clears a half-applied qdisc, and `lab.sh all` tears
  the whole lab down if any stage (including the RTT check) fails.
- **No `ip`/`tc` by hand**: don't run mutations outside these scripts;
  the guards and the dry-run plumbing live in `lib.sh`.

## Dry run

`lab.sh --print ...` (or `export NEARRTC_PRINT=1` on any script) prints
every command as `+ ...` lines and executes nothing — no root, no
iproute2. Use it to review exactly what a profile will do before
running it, e.g. `lab.sh --print apply N07`.

## Scripts

| Script | Purpose |
|---|---|
| `check-host.sh` | read-only probe: iproute2, iputils, cargo, versions |
| `netns-up.sh` | create `nearrtc-a`/`nearrtc-b` + veth pair, smoke ping |
| `netem-apply.sh` | apply one N00-N07 profile with tc netem |
| `verify-rtt.sh` | ping across the lab, compare measured RTT to the matrix |
| `netns-down.sh` | idempotent teardown (safe on a half-up lab) |
| `lab.sh` | wrapper for all of the above; `--print` dry run |
| `lib.sh` | shared guards, naming, the N00-N07 table |
| `../turn/relay-fallback.sh` | local coturn, relay-only Chromium ICE, measured userspace impairment |
| `run_measured_profiles.py` | measure N00–N04 and N06 RTT/loss on the userspace UDP path |
| `run_migration_lab.py` | Direct outage on loopback: every class migrates to the Relay and returns after hysteresis |

## RTT convention

The matrix RTT is a **round-trip target**: `netem-apply.sh` configures
roughly **half of it per direction**, and `verify-rtt.sh` checks the
measured round trip against the full value within
`jitter + max(rtt/10, 5ms)`. The average is taken over received replies
only, since N03/N04 lose up to 20%.

Special realisations (see `lib.sh` / `netem-apply.sh`):

- **N05** step change: `--phase 1` applies the N01 leg (50ms/0%/35Mbps),
  `--phase 2` the N04 leg (400ms/20%/8Mbps).
- **N06** burst loss: netem Gilbert-Elliot (`loss gemodel 1% 8% 90% 0%`),
  ~10% average loss arriving in bursts.
- **N07** asymmetric: `nearrtc-a0` egress 150ms/20ms/5%/8Mbit vs
  `nearrtc-b0` egress 50ms/5ms/1%/35Mbit (150+50 = 200ms RTT).

## Conformance

The N00-N07 table exists in three places that must agree:
`docs/NETWORK_TEST_MATRIX.md` (source of truth), `lib.sh`
(`nearrtc_profile_table`), and `nearrtc_netlab::PROFILES` in the Rust
crate. CI enforces this with `bash -n` over the scripts plus
`cargo test -p nearrtc-netlab --test netem_profiles`, which parses the
shell table as text and compares it with the document row by row.
