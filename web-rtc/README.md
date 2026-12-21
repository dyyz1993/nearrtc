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

## Run

```sh
node web-rtc/run-interop.mjs --json /tmp/interop.json   # direct
bash web-rtc/smoke.sh                                   # fail-on-error wrapper
```

Requirements: a local Chrome/Chromium binary (`google-chrome` by default; use
`--chrome <bin>` or `CHROME_PATH`), Node ≥ 21. Everything runs offline against
`file://`; the page needs no HTTP server and no network. `--stun <host>` is
available to additionally observe `srflx` candidates (this is the only optional
network use, and it is not part of the baseline).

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
- **No relay/TURN leg is exercised.** Both peers sit on the same host, so ICE
  connects via a `host`/`host` pair. A relay path (`relay` candidate pair)
  requires a TURN server and credentials, which this baseline deliberately
  does not include. TURN behavior must be validated separately against a real
  TURN deployment (e.g. coturn); it is out of scope here.
- **No cross-host or browser-to-browser connectivity.** One page, one process.
  NAT traversal, `srflx`/`prflx` candidates without `--stun`, and real-world
  signaling between machines are not covered.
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
