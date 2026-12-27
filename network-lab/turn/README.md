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

## Authenticated relay (`relay-auth.sh`)

`relay-auth.sh` proves the relay leg is gated by authentication. It starts
a second coturn on `127.0.0.1:3479` with `use-auth-secret` — the TURN REST
API mechanism, where the credential is *time-limited*: the username is a
unix expiry timestamp and the password is
`base64(HMAC-SHA1(secret, username))`, generated with `openssl` from
`NEARTC_TURN_SECRET` (default `neartc-rest-secret`, TTL 300 s). The source
config is `turnserver-auth-secret.conf`; the script regenerates it into
`run-auth/` with the run's secret and its own relay port range (49201–49240)
so the long-term-credential lab on 3478 is untouched.

Four browser cases run against it (`iceTransportPolicy=relay`):

| Case | Credential | Required outcome |
| --- | --- | --- |
| `invalid-username-401` | username is not an expiry timestamp, HMAC otherwise correct | ICE fails (server answers 401), within 8 s |
| `expired-credential` | expiry in the past, HMAC correct | ICE fails within 8 s |
| `tampered-credential` | valid expiry, password HMACed with a different secret | ICE fails within 8 s |
| `valid-credential` | `username = <now + TTL>`, `base64(HMAC-SHA1(secret, username))` | `relay` candidate pair and an open DataChannel |

"Within 8 s" is measured by the page itself (`durationMs` from page load to
`done`), so Chrome launch and driver teardown do not distort it. The
summary verdict lands in `run-auth/auth-result.json`; the script exits
non-zero if any case gets the wrong outcome.

## Run

```sh
bash network-lab/turn/relay-fallback.sh
sudo NEARTC_TURN_PRIVILEGED=1 bash network-lab/turn/relay-fallback.sh
bash network-lab/turn/relay-auth.sh
```

`turn-up.sh` / `turn-down.sh` start and stop only the process recorded in
`network-lab/turn/run/turnserver.pid`. `relay-auth.sh` owns
`run-auth/turnserver.pid` the same way and stops its server on exit.

## Limits

- Both browser peers still live in one page on one host. This proves the
  relay leg, not cross-host NAT traversal.
- WireGuard provides connectivity and encapsulation. Delay and loss still
  come from the userspace proxy.
- `tc netem` remains unavailable on this kernel; see `docs/REQUIREMENTS_TURN.md`.
