# NearRTC desktop apps (macOS, vertical slice)

The first real pipeline for the NearRTC video transport: a **host** that
captures the screen with ScreenCaptureKit, encodes with VideoToolbox and sends
through the NearRTC worker, and a **viewer** that receives, decodes with
VideoToolbox, shows the picture in a Metal window and sends keyboard / mouse
back to the host. The transport itself is unchanged: the Python supervisor
(`network-lab/video/resumption.py`) and the Rust worker (`neartc-video`).

This is a measurement rig and an integration sketch, not a product: pairing is
the lab's shared key + directory, input travels on its own TCP channel, and the
only client is this macOS viewer.

```
host machine                                   viewer machine
ScreenCaptureKit ─▶ VideoToolbox H.264 ─▶ resumption.py sender --avcc ─▶ neartc-video
                                                                 │ UDP (NearRTC records)
CGEvent injection ◀─ TCP input port ◀─ NearRTCViewer ◀─ resumption.py viewer --records ◀─ neartc-video
                                     │
                                     ├─▶ VideoToolbox decode ─▶ Metal layer ─▶ screen
                                     └─▶ latency probe (click → present time)
```

## Build

```bash
cargo build --locked --release --manifest-path crates/Cargo.toml --bin neartc-video   # worker
python3.12 -m venv ~/.venvs/nearrtc-video && ~/.venvs/nearrtc-video/bin/pip install cryptography
cd apps/macos && swift build -c release
.build/release/NearRTCHost --lab ../../network-lab/video …        # --python can point at the venv
```

Both ends need the same pairing key file (64 hex characters, mode 600) and a
directory address; check the fingerprints first (`shasum -a 256 <key file>`).

## Run

```bash
# host: capture + encode + send; input port for the viewer; the probe window is what the latency probe clicks
NearRTCHost --lab <network-lab/video> --key-file ~/.nearrtc-pair.key \
  --directory <viewer-ip>:45780 --local <host-ip>:45782 --input-port 45790 --kbps 8000 --fps 30 --width 1920

# viewer: directory here, receive + decode + show, input to the host, click once a second and time it
NearRTCViewer --lab <network-lab/video> --key-file ~/.nearrtc-pair.key --directory-here \
  --directory 0.0.0.0:45780 --local <viewer-ip>:45781 --input-host <host-ip>:45790 --probe 1 --run-seconds 60
```

`--directory` is the supervisor's rendezvous (TCP); the viewer can host it with
`--directory-here`. `--animate` keeps the probe window changing at 60 Hz so the
stream carries steady motion. `--probe-window never` skips the probe window.

### No permissions yet: synthetic source

`--source synthetic` replaces the screen by drawn frames (same layout as the
probe window plus a moving bar) through the same encoder, supervisor, worker,
decoder and Metal window. Viewer clicks flip the probe block inside the frames
instead of being injected, so the click-to-present chain is still timed — minus
the host's cursor-to-screen step. Both ends can run on one machine:

```bash
NearRTCHost --lab … --key-file … --source synthetic --width 1280 --height 720 --kbps 4000 \
  --directory 127.0.0.1:45780 --local 127.0.0.1:45782 --input-port 45790 --exclude-app NearRTCViewer --animate
NearRTCViewer --lab … --key-file … --directory-here --directory 127.0.0.1:45780 --local 127.0.0.1:45781 \
  --input-host 127.0.0.1:45790 --probe 1 --run-seconds 60 --width 640 --window-corner br
```

Logs go to stderr and, with `--log-file <path>`, to a file as well (needed when
the app was started through `open -a`): `host pid` first, then `host-stats` /
`viewer-stats` every 2 s (frames, kbps, decode and present times), one `probe`
line per measured click, a `viewer-summary` line on exit (`median_ms`,
`p95_ms`, `max_ms`, `missed`). `capture-luma` is the mean brightness of the
first captured frame: near 0 means the capture is not really allowed.

### Two-host and weak-path runs

The host passes `--shape <text>` and `--arm quick|replay|latest` to the sender
(the two-host bench's user-space shaper and the lab's protection arms; the
shaper's address is what the directory hands out, so both directions go through
it), and has three knobs for the sender's own bursts, which are what breaks a
rate-limited path (see `docs/VIDEO_APP_CROSS_ZH.md`):

- `--min-idr-ms` — forced keyframes no closer than this (the receiver asks
  often under loss);
- `--rate-limit-pct` — VideoToolbox `DataRateLimits`, at most this share of
  the target bitrate per second; 100 is what kept a 5 Mbps capped path alive;
- `--kbps` — the encoder's average target.

`--rate-control` hands the bitrate to the sender instead of fixing it: the
supervisor (`resumption.py --rate-control <kbps> --start-kbps <n>`) reads the
receiver's reports — the rate its latest packet train arrived at is the link's
drain rate, the age of the frame it acknowledges is the queue on the way — and
moves the encoder target between `--start-kbps` (2500) and `--kbps` (additive
up, multiplicative down, 70 % of the link at most) through `B <kbps>` lines;
the host applies them with `setBitrate`. The link rate is the median of the
last five seconds of the receiver's samples (each sample is a snapshot at
pulse time, so single ones under- or over-read), and the bound and the target
leave each other alone within a tenth, or they chase each other on a steady
link. With it the worker also paces
(`NEARRTC_PACE`): each frame is spread over the time twice the measured link
rate needs instead of a fixed 8 ms, so a shaper's queue never sees a burst.
Without `--rate-control` nothing changes: the lab's baselines were taken with
the 8 ms spread. The sender logs each move as `budget <kbps> kbps: <why>`.

The arm's flags go on every frame (`eco=True` in `stream_records`), and the
receiver reads its mode from them: with the auto bit it measures the rate of
each arriving packet train and reports it (the sample the controller and the
pacing need), and on the latest arm small delta frames go out with a diagonal
check. Until round 4 the app's sender left them off, so the receiver never
entered auto mode — no link-rate sample ever reached the controller, the
pacing never engaged, and latest and replay were the same transport in every
app run (`--arm` only changed the worker's role). `ack-sample` lines in the
sender's log show whether the samples arrive: four fields, the last nonzero.

`host-stats` carries `keys=`, `idr_req=`, `key_kb=`, `max_au_kb=`, the
encoder's current `target=`, the worst `enc_ms=` (submit to callback) and
`rebuilds=` so a keyframe storm, an oversized IDR, a slow encoder or a
controller that never moved is visible; the sender's `shaper-stats` line
(`overflow` against `lost`, `peak_backlog_ms`) tells a queue blown by bursts
from plain loss.

### The probe measures the click it names

The probe window paints its surround at `0.10 + 0.08 × (count mod 10)` grey, so
every frame says which click it shows; the viewer reads that off the patch it
samples and times that click's send-to-present. Until round 4 the surround
only flipped, and the viewer paired each flip with the oldest click still
waiting: any flip the viewer never saw — video that started after the clicks
(1 of 4 loopback runs, pairing 1.3 s late), a gap, two clicks inside one
captured frame — shifted the pairing by one click interval for the rest of the
run. That was the "picture a constant 2 s late" of rounds 2 and 3 (6 of 37
runs): at 30 ms from click to capture and no backlog anywhere, only the probe's
bookkeeping was late. Clicks now wait only for the first frame and then keep
their pace whatever the video does — a freeze shows up as slow clicks, never
as a probe that waits for the picture (a 2 s host stall in one run went
unmeasured until this was changed) — and a click whose frame never comes is
counted as missed, never paired with the next flip. The synthetic source's
plain flip is still paired the old way.

`--diag-capture` dates every click three ways — `probe-click` (the call),
`probe-draw` (the draw that first shows it), `capture-flip` (the first captured
frame that shows it, with the frame's screen timestamp against the call) — and
logs `capture-lag` every second (the median age of the last two seconds of
frames, screen timestamp to arrival); `main-stall` marks a main thread held up
for half a second or more. `--capture-watchdog` rebuilds the screen stream
when that median age stays over 400 ms for two seconds (`capture-rebuild`).

## Permissions

The host needs **Screen Recording** (capture) and **Accessibility** (CGEvent
posting), and macOS grants both to the *responsible process*. A binary started
from ssh is responsible for itself and gets neither: `startCapture` fails or
the frames come out black, `accessibility trusted=false` in the log. The way
out is a bundle LaunchServices starts:

```bash
apps/macos/make-app-shell.sh apps/macos/.build/release ~/Applications host     # NearRTCHost.app, ad-hoc signed
open -a ~/Applications/NearRTCHost.app --args --lab … --key-file … --log-file /tmp/nearrtc-host.log …
```

Grant Screen Recording and Accessibility to `NearRTCHost` in System Settings
(drag the bundle into the lists if the `+` button asks for an admin password),
quit it and launch again. Trust the log, not
`CGPreflightScreenCaptureAccess`: `accessibility trusted=true`, `capture-luma`
well above 0 and `host-stats kbps` in the expected range mean it works. A
rebuilt bundle is a new identity (ad-hoc signature) and has to be granted again.

The viewer needs no permission: it times presentation from Metal's
`presentedTime` and reads its probe patch from the decoded frames.

## What it measures, what it does not

- Input-to-screen latency on one clock: the click leaves the viewer and the
  frame that shows the flip is presented on the viewer, both stamped with the
  viewer's mach clock. It includes the host app's reaction and the host's
  cursor-to-screen path; it does not separate them.
- Decode time per frame, arrival-to-present time, received bitrate, drops.
- With `--source synthetic` the same numbers without the capture and injection
  steps, so the two runs show what the real desktop path adds.
- It does not measure host-side encode cost (read that from the host's own
  tools) and does not do NAT traversal, multipath or encryption setup beyond
  what the lab supervisor already does.
