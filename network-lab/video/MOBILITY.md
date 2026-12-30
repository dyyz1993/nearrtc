# Historical mobile outage and peer-port trials

This archive describes the previous fixed-peer build. The current wire
format and feedback mechanism changed. Use [roaming](ROAMING.md) for
current measurements and reproduction commands.

[Event measurements](mobility-results.csv) from one Linux machine. These
schedules are illustrative stress cases. No radio trace, aircraft, train,
real Tailscale handoff or physical IP change was involved.

## Results

Milliseconds from restored connectivity to the first *fresh* picture in a
sequence of three advancing IDs within 200 ms. Only pictures captured after
connectivity returns qualify. Three trials per profile with the reverse
heartbeat enabled. Values are medians, lower is better.

| Outage | TailRTC + web session | NearRTC lab | Faster NearRTC trials |
|---|---:|---:|---:|
| 250 ms | 417 | 312 | 3/3 |
| 800 ms | 395 | 281 | 3/3 |
| Three short cuts within 1.35 s | 310 | 313 | 1/3 |
| 3.2 s | 256 | 278 | 0/3 |
| 8.25 s | 434 | 311 | 3/3 |
| 34.25 s | 3850 | 317 | 3/3 |
| 800 ms then 9 s on a new UDP port | 1488 | **No recovery on new port** | 0/3 |

The last row's NearRTC CSV values (median 9304 ms) include waiting for
the original port to return. The Rust receiver uses connected UDP sockets
pinned to a configured peer. Its reverse heartbeat alone cannot authorize
a new peer port. The reference recovered in all three trials during the port
change with no new SDP offer. The proxy changes the source port seen by the
native endpoint (TailRTC sender or NearRTC receiver). The browser-facing
TURN connection and separate NearRTC feedback endpoint stay fixed. This
isolates peer-port handling, with different endpoint roles on the two sides.

The original Rust lab receiver stopped after two idle seconds. In check5
it displayed frame 125, then failed to resume after a 3.2 s blackout.
An empty CSV recovery time means no qualifying sequence before the test
ended. The new bounded idle wait is 45 s. Trials rail1 and air1 isolate
the longer wait without reverse heartbeats. All other trials used the new
wait and heartbeat. Beyond 45 s there is no automatic NearRTC session
rebuild in this lab. A lost final packet can now delay shutdown.

## Reference and scope

* The harness compiles [TailRTC](https://github.com/LewisOrton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/tailrtc/src/tailrtc_transport.c#L531-L577)
  with OpenSSL outside the Rust build. Its transport can verify a pending
  peer via STUN before changing the active address. It also checks STUN
  consent after 30 s. The [original web session](https://github.com/LewisOrton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/web/session.js#L531-L567)
  waits 1.5 s after a disconnected event. The automatic retry schedule
  starts at 250 ms and backs off to 5 s with a 120 s retry budget.
  Browser outage detection adds its own delay. A failed state skips the
  grace period. During the 34.25 s cuts we observed nine offer attempts
  per trial, including the successful one.
* A local harness supplies the host API and page scaffolding. Browser
  policy requires proxied WebRTC, so the harness injects loopback-only
  TURN over TCP via coturn and directs the answer candidate through the
  UDP impairment proxy. No network-state events are injected into the
  page. A replacement offer while offline gets HTTP 503 after one-way
  delay. Online signaling incurs one simulated RTT. Actual HTTP timeouts,
  radio handovers, OS network events and host authorization can change this.
* NearRTC runs the Rust lab sender and receiver over one loopback path
  with frame authentication. Playwright hands decrypted media to WebCodecs.
  The optional **lab-only** reverse channel sends a 40-byte authenticated
  heartbeat about every 50 ms with its own random per-run key. A jump of
  four or more sequence steps triggers an intra frame. This does not handle
  forward-only loss. It is separate from the normal video endpoint.
* Both senders use software H.264 at 640×360, 30 Hz, 1 Mbps target, one-second
  max GOP and the same moving test pattern. The reference encoder responds
  to keyframe requests. This simple pattern isolates recovery, with no
  bitrate adaptation or bandwidth cap. The two media stacks and extra
  relay differ. CPU scheduling and viewer buffering affect the measurements.
  Small differences near one frame interval are inconclusive.
* The proxies apply 120.35 ms one way and discard packets entering during
  the cut. The rail sequence includes 200/250/400 ms interruptions separated
  by 250 ms, scored as one event from the final return. The viewer reads
  complementary 16-bit frame IDs via Chromium video frame callbacks. Its
  clock and the source clock share the same host. This is a presentation
  estimate, not a physical input latency measurement. The `-10` offer time
  in traces marks startup before source timing begins.

## Historical setup

Use the [video lab setup](README.md) through the pinned checkouts. Also
install local coturn (`turnserver`), a C compiler and OpenSSL 3 development
headers. Only use the trusted pinned sources in an isolated lab. The
reference code binds an ephemeral UDP port. The proxies and relay use
loopback. No fleet keys are needed. Set TURN_SERVER and TURN_LIB if running
an unpacked coturn binary with private dependencies.

The old timeout-only control used no feedback. Current transport feedback
is always active, even if the extra lab heartbeat is omitted.
