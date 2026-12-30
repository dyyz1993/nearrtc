# UDP roaming and video recovery

Both viewers recovered in all 36 scored events across 18 paired sessions.
NearRTC displayed fresh moving video sooner in 34 events. If differences
smaller than one frame at 30 Hz are treated as ties, the split is 33 faster,
2 tied and 1 slower. These are observations from one Linux host. Events
within a session share state. Three repeats give limited evidence about
variance and do not establish a general performance advantage.

## Recovery after the link returns

[All observations](roaming-results.csv) in milliseconds. Timing starts at
the scheduled end of a blackout. The first qualifying picture must have
been captured after that point, with two further advances within 200 ms.
Both viewers use Chromium video frame callbacks and complementary frame
numbers read from displayed pixels. Results exclude the outage itself.
The values below are **medians of three runs**. The last column uses
strict comparisons before rounding.

| Simulated event | NearRTC ms | TailRTC + web ms | NearRTC faster |
|---|---:|---:|---:|
| UDP port change after 800 ms outage | 228 | 2444 | 3/3 |
| Host Wi-Fi → wired LAN | 411 | 1347 | 3/3 |
| Host wired LAN → Wi-Fi | 160 | 2177 | 3/3 |
| Viewer Wi-Fi → wired LAN | 513 | 1993 | 3/3 |
| Viewer wired LAN → Wi-Fi | 510 | 2526 | 3/3 |
| 250 ms outage | 278 | 398 | 3/3 |
| 800 ms outage | 277 | 398 | 3/3 |
| Three cuts in 1.35 s | 280 | 350 | 3/3 |
| 3.2 s outage | 267 | 298 | 1/3 |
| 8.25 s outage | 307 | 1060 | 3/3 |
| 34.25 s outage | 282 | 4179 | 3/3 |
| 51.25 s outage | 281 | 1794 | 3/3 |

* The 3.2 s result is mixed. NearRTC took 444, 262 and 267 ms versus 381,
  298 and 246 ms. The medians hide two slower runs.
* In the 51.25 s case NearRTC took 979, 281 and 281 ms. During the first
  run the source stalled for several frames around recovery. We kept it.
  Several sessions ran concurrently. In all three 34.25 s trials the web
  session made nine fresh offer attempts, and in the 51.25 s trials it made
  twelve. Retry timing relative to link restoration affects the result.
* The [previous fixed-peer transport](MOBILITY.md) waited until the old
  port returned, about 9.3 s. The current scorer requires recovery within
  the 9 s alternate-port interval. NearRTC presented 229, 245 and 263 fresh
  pictures in that interval. Both stacks recovered without another offer
  in every migration trial.

## What the comparison covers

The externally built [TailRTC transport](https://github.com/LewisOrton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/tailrtc/src/tailrtc_transport.c#L531-L577)
can verify a pending peer via STUN. The [web session](https://github.com/LewisOrton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/web/session.js#L531-L567)
allows 1.5 s after a disconnected event before retrying, with exponential
backoff from 250 ms to 5 s and a 120 s budget. The lab runs this code against
a local host API. A new offer gets HTTP 503 during a cut and costs one
simulated RTT online. Browser connection state changes happen naturally.

The [upstream feature table](https://github.com/LewisOrton/tailremote/blob/aeb64bb4d9c464598ba08d858b5579ca5a609117/tailrtc/README.md#L16)
lists no built-in TURN relay. Tailscale can independently relay via DERP.
This environment requires a local TURN/TCP hop for Chromium WebRTC. That
extra hop is confined to the reference harness. NearRTC uses direct loopback
UDP and feeds decrypted frames to WebCodecs via Playwright. The extra hop,
different buffering, session policies and host scheduling all affect elapsed
time. No product relay was added. The test compares these end-to-end lab
pipelines, with no isolation of transport algorithm cost.

Both sides use a common 640×360 moving pattern at 30 Hz, separate software
H.264 encoders targeting 1 Mbps with one-second GOPs and keyframe feedback.
Each UDP proxy delays packets by 120.35 ms per direction (240.7 ms RTT).
It discards packets entering during blackouts, including feedback. There is
no extra random loss, bandwidth cap or rate adaptation. Three short cuts
separated by 250 ms count as one event timed from the last restoration.

* `rebind` replaces the sender's apparent UDP port at the NearRTC receiver.
* `wifi_host` and `wifi_viewer` simulate a 350 ms break in each direction,
  changing the peer from 127.0.0.1 to 127.0.0.2 on a new socket and back.
  They change the apparent peer of the NearRTC receiver and sender,
  respectively. The reference native endpoint always sees its viewer move.
  The viewer case gives the closest role match. Only the replacement route
  carries replies while it is active. Each NearRTC log must record both
  validations. These are endpoint changes on loopback. No real interface
  switch, NAT, Tailscale tunnel, aircraft or train was involved.

## Transport changes and limits

Use matching v2 endpoints and a fresh secret per run. The Python endpoints
pass a derived 32-byte secret to Rust on stdin. Each path and direction
uses a separate HKDF-derived HMAC key. Datagrams carry a type, sequence
and SHA-256 tag, with a 128-packet replay window. The maximum UDP payload
is 1200 bytes. Frames retain AES-GCM protection.

Verified media can reach the decoder immediately. Redirecting outbound media
requires the new source to return an authenticated response to a random
128-bit challenge. Each path keeps one candidate for up to 3 s with 200 ms
retries. Feedback shares the media socket. The viewer sends pulses at about
25 ms intervals and requests a keyframe on stalls. After two seconds without
previously established feedback the sender suppresses traffic on that path
except for probes. Recovery requests an intra frame. A dual-path striped
sender assigns whole frames to the surviving path during confirmed downtime.
Loss can occur before detection. The receiver exits after 150 s without media,
so a lost final packet can delay shutdown.

The test retains session state. A peer must still be reachable at a known
address to learn the new one. Simultaneous loss of both addresses, a process
restart, a change of address family or expiry of session state requires
external discovery or renegotiation. For a local route change use a wildcard
bind in the chosen address family. See [endpoint instructions](README.md#separate-hosts-untested).

## Reproduce

Follow [setup](README.md#reproduce-from-the-repository-root) through the pinned
TailRemote checkout. Also install coturn, a C compiler and OpenSSL 3 development
headers. Use an isolated lab host. For an unpacked coturn set TURN_SERVER
and TURN_LIB to its executable and library directory. Leave the optional
separate Python heartbeat disabled. The CSV pulse flag includes native feedback.

```bash
cargo build --release --locked --manifest-path crates/Cargo.toml --bin neartc-video
mkdir "$work/roaming"
for n in 1 2 3; do
  for profile in rail air long rebind wifi_host wifi_viewer; do
    python -B "$lab/mobility.py" "$work/tail" "$work/roaming/$profile$n.json" --case "$profile" || exit 1
  done
done
python -B "$lab/score_mobility.py" "$work/roaming/"*.json
python -B "$lab/check_failover.py"
```

The final check is independent of the table. It stripes two-fragment test
records over two loopback paths, cuts path zero for four seconds, then
restores it. The checked stable windows delivered 20/20 before the cut,
35/35 during confirmed failover and 15/15 after recovery. It excludes the
detection interval and tests reassembly only.
