# WebRTC stack and gateway boundary

## Decision

V0.1 uses the WebRTC stack shipped by Chromium. No separate media gateway,
SFU, or TURN provider is selected for the browser leg.

- Browser peers speak standard SDP, ICE, DTLS and SCTP.
- The default smoke test is two `RTCPeerConnection`s in one page.
- `web-rtc/run-cross-process.mjs` repeats that negotiation across two
  Chromium processes on one host, with a local HTTP signaling server.
- Relay fallback uses a local coturn. See `docs/REQUIREMENTS_TURN.md`.

## What this is not

A proprietary multipath overlay is not browser WebRTC. NearRTC path
selection, striping and replication run outside the browser. A browser
page cannot be taught that overlay protocol, and this repository does not
claim transparent browser multipath.

Cross-host negotiation between two machines is still open. Two processes
on one host prove signaling and ICE across process boundaries; they do
not prove NAT traversal between hosts.

## Why no gateway

A gateway would be required if browsers had to speak a non-WebRTC wire
protocol. They do not. Adding an SFU now would mix media forwarding with
the multipath research baseline before the packet path itself is finished.
