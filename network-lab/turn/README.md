# Local TURN / relay fallback lab

Self-hosted relay for `docs/ISSUES.md` item 15. The requirements from the
user are recorded in [`docs/REQUIREMENTS_TURN.md`](../../docs/REQUIREMENTS_TURN.md):
run our own TURN on the LAN, and control the path with a VPN or another
local impairment method.

## What this lab does

1. Starts `coturn` on `127.0.0.1:3478` with long-term credentials.
2. Runs the Chromium interop probe with the default ICE policy and checks
   for a `host` candidate pair.
3. Runs the same probe with `iceTransportPolicy=relay` and checks for a
   `relay` candidate pair and a working DataChannel.
4. Repeats the relay-only probe with no TURN server and requires failure.
5. Measures UDP RTT through a userspace impairment proxy (delay/jitter),
   because this kernel has no `sch_netem`.
6. Optionally builds a WireGuard tunnel between two namespaces
   (`NEARTC_TURN_PRIVILEGED=1`).

Lab credentials are local test values (`neartc` / `neartcsecret`), not
production secrets.

## Run

```sh
bash network-lab/turn/relay-fallback.sh
sudo NEARTC_TURN_PRIVILEGED=1 bash network-lab/turn/relay-fallback.sh
```

`turn-up.sh` / `turn-down.sh` start and stop only the process recorded in
`network-lab/turn/run/turnserver.pid`.

## Limits

- Both browser peers still live in one page on one host. This proves the
  relay leg, not cross-host NAT traversal.
- WireGuard provides connectivity and encapsulation. Delay and loss still
  come from the userspace proxy.
- `tc netem` remains unavailable on this kernel; see `docs/REQUIREMENTS_TURN.md`.
