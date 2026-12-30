# Recovering a video stream after both endpoints move

The [original video transport](ROAMING.md) verifies a new source when a packet
can reach at least one peer. If both previous addresses stop working, neither
peer can discover the other's new address through the old media path alone.

[resumption.py](resumption.py) provides an optional supervisor and a directory
for one authorized pair. A stable control address, one dedicated shared pairing
secret and a route between advertised UDP addresses are required. Use the
CLI on an isolated trusted IPv4 lab LAN or overlay. No directory is started
by the ordinary fixed-peer CLI. No external service or media relay is deployed.

## Lifecycle

1. A supervisor refreshes its entry over TCP, advertising a role, random
   process identifier and a reachable IP and port. A wildcard local bind
   advertises the source address the OS selected to reach the directory.
   The in-process API can use an explicit mapping provider. The supervisor
   holds one query at a time and waits 200 ms between successes.
2. Both directions authenticate the exchange with distinct HMAC labels.
   Each exchange includes independent client and directory nonces. The server
   serializes registrations per role and discards late older requests.
   Entries expire after five seconds. An unchanged pair keeps its epoch.
   A new address, boot, expired entry or directory restart produces a fresh
   random epoch. The two peers converge on the latest pair through polling.
3. Supervisors derive new media keys, close the old Rust workers and start
   new workers with reset packet counters. An exited worker causes a new
   boot ID. The receiver monitors the supervisor pipe for EOF to release its
   port even if the parent dies. The sender waits for a keyframe. If an
   encoder is attached through the API it can respond to the refresh callback.
   The CLI uses the next periodic IDR of a paced Annex B input.
4. Sudden directory loss leaves an existing media pair running. New address
   discovery and restart recovery wait for the directory to return. After
   lease expiry, the next registration can cause an extra media restart.
   The CLI expects the OS or operator to relaunch a terminated supervisor.
   A running supervisor restarts the transport automatically.

## Run

Use the Python environment and release build from the [video setup](README.md).
Give each of the three processes the same fresh 32 random bytes as hex in
`NEARRTC_PAIR_KEY` through a secret manager. Retain the pairing secret
across the restarts being tested. Never pass it on the command line, commit
it or reuse it across independent pairs. Use one sender and one viewer
per directory. The examples assume a private network with a stable directory
at 10.0.0.9. Run from the repository root in separate shells.

```bash
python -B network-lab/video/resumption.py directory 10.0.0.9:45780
python -B network-lab/video/resumption.py viewer 10.0.0.9:45780 --local 0.0.0.0:45781 |
  ffplay -fflags nobuffer -flags low_delay -f h264 -
ffmpeg -re -stream_loop -1 -i clip.mp4 -an -c:v libx264 -preset ultrafast -tune zerolatency \
  -g 30 -x264-params repeat-headers=1 -f h264 - |
  python -B network-lab/video/resumption.py sender 10.0.0.9:45780 --local 0.0.0.0:45782
```

`python -B network-lab/video/check_restarts.py` runs the CLI locally. It
checks decoded output after initial startup, a hard restart of both Python
supervisors on the original ports, then a restart with new addresses and
a restarted directory. It uses a small all-IDR test pattern with a distinct
luminance for each boot. See [QHD measurements](QHD.md) for separate 1440p
worker and browser recovery results.

## Adaptive sender

For [motion-first encoding](MOTION.md), replace the sender pipeline with
a paced I420 input. Use the same build on both ends. Remove `--protect`
to disable the extra parity traffic when bandwidth is scarce. The receiver
detects parity automatically. Add `--reserve` to cap video at 9.6 Mbps while
retaining the 1440p60 target. The encoder responds to refresh requests and
starts a new keyframe on a change in resolution or bitrate.

```bash
ffmpeg -re -stream_loop -1 -i clip.mp4 -an -vf scale=2560:1440,fps=60 -pix_fmt yuv420p -f rawvideo - |
  python -B network-lab/video/resumption.py sender 10.0.0.9:45780 --local 0.0.0.0:45782 --adaptive-i420 --protect
```

## Limits

* This is a lab trust model. Signaling metadata remains visible. The directory
  and both endpoints know the secret. Directory compromise or a second client
  using the same secret can take over the pair. There is no identity service,
  forward secrecy, revocation workflow, traffic flood protection or storage of
  long-term credentials. Use an authenticated private environment.
* The default discovery assumes a routable local address and port. It cannot
  discover an arbitrary public NAT mapping or penetrate double symmetric NAT.
  Subnet overlap, network isolation and captive portals can prevent recovery.
  No IPv6 transition, account login, input state or clipboard session is restored.
* The managed path currently uses one UDP route per endpoint. The two-path
  failover test applies to the original transport. A worker rotates after
  1,000,000 submitted frames or 150 s of receiver inactivity, and the next
  session needs a fresh decodable keyframe. These limits can cause a visible gap.
