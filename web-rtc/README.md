# web-rtc — Chromium WebRTC interoperability baseline

A minimal, self-contained probe that proves the browser leg of NearTC works:
standard WebRTC (SDP offer/answer, ICE, DTLS, SCTP DataChannel) between two
`RTCPeerConnection` peers inside one page of headless Chrome. No signaling
server, no media server, no npm dependencies — the driver uses Node built-ins
only (Node ≥ 21 built-in `WebSocket`, with the `ws` package as an optional
fallback if present).

## Files

| File | Purpose |
| --- | --- |
| `interop.html` | The probe page: two peers in one document, offer/answer + trickle ICE in JS, DataChannel probe/echo, rendered result table, `window.__NEARTC_INTEROP__` for automation. |
| `run-interop.mjs` | Node driver: launches headless Chrome with a temporary user-data-dir, drives the page over CDP, prints the result JSON, exits non-zero on failure. |
| `smoke.sh` | Runs the driver and fails on non-zero exit; writes `interop-result.json` (overridable via `NEARTC_INTEROP_JSON`). |
| `interop-result.json` | Generated output — not tracked. |
| `cross-peer.html` | One peer page for the cross-process and namespace runs. |
| `run-cross-process.mjs` | Two Chrome processes on one host. |
| `cross-host.sh` | Two network namespaces, one Chrome each. Needs root. |
| `run-cross-host.mjs` | Signaling server, or one namespace peer driven over CDP. |
| `tcp-forward.py` | Lets the namespace peer reach Chrome DevTools on localhost. |

## Run

```sh
node web-rtc/run-interop.mjs --json /tmp/interop.json   # direct
bash web-rtc/smoke.sh                                   # fail-on-error wrapper
```

Requirements: a local Chrome/Chromium binary (`google-chrome` by default; use
`--chrome <bin>` or `CHROME_PATH`), Node ≥ 21. Everything runs offline against
`file://`; the page needs no HTTP server and no network. `--stun <host>` is
available to additionally observe `srflx` candidates. `--turn`, `--turn-user`,
`--turn-cred` and `--ice-policy relay` drive the local TURN lab.

Exit code is `0` only when ICE reached `connected`/`completed`, DTLS/SCTP
reached `connected`, and the DataChannel delivered a probe round-trip. The
driver independently re-checks those fields rather than trusting the page's
own `ok` flag.

## What is proven

On Chrome 157 (headless) the baseline demonstrates, end to end in one page:

- SDP offer/answer exchange between two `RTCPeerConnection`s.
- Trickle ICE: candidates are exchanged as they are gathered, buffered until
  the peer's remote description is applied, and applied with `addIceCandidate`.
- ICE reaching `connected` (host↔host pair; loopback — no STUN/TURN needed).
- DTLS handshake completing and SCTP associating (`dtlsState`/`sctpState`
  `connected`).
- An `RTCDataChannel` opening and delivering a probe message that is echoed
  back, with the measured round-trip time in milliseconds.
- Reporting of the selected candidate pair type from `getStats()`
  (`host/host` on the baseline; `srflx` appears only with `--stun`).
- A machine-readable result via `window.__NEARTC_INTEROP__ = {...}`
  (`done: true`, `ok: true|false`, per-peer ICE state, trickle counts, DTLS/
  SCTP state, DataChannel state, RTT, candidate pair, errors, log).

The rendered table in `interop.html` shows the same values: ICE state,
DTLS/SCTP state, DataChannel state, message round-trip, and candidate pair
type.

CI runs this as a job in `.github/workflows/webrtc-interop.yml` (installs
Chrome, runs `smoke.sh`, uploads the JSON result as an artifact).

## Explicit boundary — what is NOT proven here

- **A proprietary multipath overlay is NOT browser WebRTC.** This baseline
  exercises only standard WebRTC as shipped by Chromium. Anything NearTC adds
  on top — custom path selection, multiple simultaneous paths, aggregation,
  scheduling across legs — is a proprietary overlay that runs *outside* the
  browser's WebRTC stack and is **not** exercised by this probe. The browser
  will always speak plain single-path WebRTC over the path it is given; a
  browser page cannot be taught NearTC's multipath protocol. This directory is
  the boundary marker for that claim: everything here is the "standard leg"
  that real browsers can do.
- **The default smoke test does not exercise a relay/TURN leg.** Both peers
  sit on the same host, so ICE connects via a `host`/`host` pair. The relay
  scenario lives in `network-lab/turn/`: a local coturn, `iceTransportPolicy=relay`,
  and a check that the selected candidate pair is `relay`.
- **Cross-process negotiation is covered.**
  `node web-rtc/run-cross-process.mjs` starts two Chromium processes and a
  local signaling server.
- **Two network namespaces are covered; two physical hosts are not.**
  `sudo bash web-rtc/cross-host.sh` puts one Chrome in each namespace.
  The successful run used host candidates `10.79.0.1` and `10.79.0.2`.
  That is still one machine. NAT traversal between hosts remains open.
- **No media.** DataChannel only; audio/video tracks are not exercised.

## Result JSON shape (`window.__NEARTC_INTEROP__`)

```jsonc
{
  "schema": "neartc-interop/1",
  "done": true,          // automation-safe completion flag
  "ok": true,
  "reason": null,
  "initiator": { "ice": { "state": "connected", "trickled": 3, "applied": 3, "endOfCandidates": true }, "connection": "connected" },
  "receiver":  { "ice": { "state": "connected", "trickled": 3, "applied": 3, "endOfCandidates": true }, "connection": "connected" },
  "dtlsState": "connected",
  "sctpState": "connected",
  "dataChannelState": "open",
  "echoChannelState": "open",
  "rttMs": 1.23,                 // probe message round-trip
  "candidatePair": {             // from getStats(); null before selection
    "state": "succeeded",
    // addresses may be empty or mDNS-obfuscated by the browser
    "local":  { "type": "host", "protocol": "udp", "address": "", "port": 42165 },
    "remote": { "type": "host", "protocol": "udp", "address": "", "port": 55320 }
  },
  "probes": { "sent": 1, "acked": 1, "attempts": 1 },
  "errors": [],
  "log": ["[timestamp] …"]
}
```
