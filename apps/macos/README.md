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
stream carries steady motion. `--no-probe-window` is implied by
`--probe-window never`.

Logs go to stderr: `host-stats` / `viewer-stats` every 2 s (frames, kbps,
decode and present times), one `probe` line per measured click, a
`viewer-summary` line on exit (`median_ms`, `p95_ms`, `max_ms`, `missed`).

## Permissions

The host needs **Screen Recording** (capture) and **Accessibility** (CGEvent
posting) for whichever process is responsible for it: launch it from a
Terminal that already has both, or grant them to the executable. Started from
ssh it gets neither and logs why; the video side still runs but captures
nothing useful. The viewer needs no permission: it times presentation from
Metal's `presentedTime` and reads its probe patch from the decoded frames.

## What it measures, what it does not

- Input-to-screen latency on one clock: the click leaves the viewer and the
  frame that shows the flip is presented on the viewer, both stamped with the
  viewer's mach clock. It includes the host app's reaction and the host's
  cursor-to-screen path; it does not separate them.
- Decode time per frame, arrival-to-present time, received bitrate, drops.
- It does not measure host-side encode cost (read that from the host's own
  tools) and does not do NAT traversal, multipath or encryption setup beyond
  what the lab supervisor already does.
