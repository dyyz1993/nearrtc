# Multi-host helpers

Scripts for the rounds described in [docs/VIDEO_HANDOFF_ZH.md](../../../docs/VIDEO_HANDOFF_ZH.md).
They assume the handoff setup: a clean checkout at `$REPO` (default `/tmp/nearrtc-video`),
a venv at `$VENV` (default `~/.venvs/nearrtc-video`) and scratch space under `$WORK_DIR`
(default `/tmp/nearrtc-video-p0`). Every script writes one log per step and appends
`name<TAB>rc<TAB>seconds` to `$WORK_DIR/<script>.tsv`, so launch it detached and poll the
summary from the console instead of holding an SSH session open:

```bash
nohup setsid bash selfcheck.sh > "$WORK_DIR/run.out" 2>&1 < /dev/null &
```

| Script | Handoff step | Runs on | What it does |
|---|---|---|---|
| `selfcheck.sh` | §3 | each Linux machine | env dump, `cargo build --release --bin neartc-video`, `cargo test`, Python unittest, `check_desktop.py`, `check_restarts.py`, `check_failover.py` |
| `round1.sh` | §4 | A and B | `udp-probe`/`udp-echo` pre-check, then `dir-*`, `viewer-*`, `sender-*` start/stop with pidfiles, `status`, `stop-all` |
| `tslog.py` | §4 | B | pass-through between `resumption.py viewer` and ffmpeg that logs `monotonic unix bytes` per chunk to `round1/viewer.ts` |
| `smoke.sh` | §5 | one Linux machine | apt deps, Playwright Chromium + `chromium` shim, pinned upstream clones, 4K source, `settle_bench.py` run, OCR score, offline report |
| `analyze_gaps.py` | — | any machine with the trial JSONs | attributes every presentation gap in `settle_bench.py` output to encoder, transport, decoder or catch-up trimming, with `nack`/`replay` timing; `--frames LO HI` dumps the per-frame pipeline timestamps |
| `ab.sh` | — | one Linux machine, patched build | runs the Latest repair arms (`base predict one_id check6 parallel combo`) over the same seeds in rotated order, one environment setting per arm, Latest mode only; see `docs/plans/2026-12-30-latest-repair-ab-design.md` |
| `summarize_arms.py` | — | any machine with the arm folders | per-arm means and per-run rows over `ab.sh` output, plus the `lab ...` switch line each worker logged |
| `bench.sh` | P1 | A and B | `viewer-start`/`viewer-stop` on B (directory, TURN, rx worker, Chromium via `bench_viewer.py`), `sender <mode>` on A (`bench_sender.py`: one trial, clock probes, merge); defaults run both roles on one machine |
| `merge_bench.py` | P1 | any machine with both halves | fits the viewer/sender clock offset from the control-channel probes and maps the raw `raw/*.sender.json` + `raw/*.viewer.json` halves onto the single-host trial schema with a `clock` section |
| `shaper.py` | P2 | inside `bench_sender.py` / `bench_viewer.py` | user-space path shaping for the near arms: one-way delay, loss, rate cap and a queue limit; the sender's worker sends through a local forwarder, the viewer's TURN last hop paces the other direction |

`round1.sh` reads the pairing key from `PAIR_KEY_FILE` (default `~/.nearrtc-pair.key`,
64 hex chars, mode 600). Deliver it with `scp`, not on a command line: the whole
`bash -c` text is visible in `ps` on the remote machine. Addresses come from
`DIR_ADDR`, `B_LOCAL` and `A_LOCAL`; defaults are the handoff's `10.0.0.9` / `10.0.0.8`
examples. The viewer pipeline is one process group (`setsid`), so `viewer-stop`
restarts the decoder together with the receiver as §4 requires.

Measuring from `viewer.ts`: stall lengths are receiver-local and exact; "time from
restart command to first chunk" crosses machines and carries clock drift. A group
killed with TERM/KILL writes no `EOF` line, so split viewer sessions by the known
restart instant. See [docs/VIDEO_ROUND1_ZH.md](../../../docs/VIDEO_ROUND1_ZH.md) for
the first measured run and [docs/VIDEO_LATEST_STALLS_ZH.md](../../../docs/VIDEO_LATEST_STALLS_ZH.md)
for the stall attribution these scripts produced.

`smoke.sh` takes the `settle_bench.py` arguments through `BENCH_ARGS` (default: the
handoff's smoke, `--start 13 --rounds 1`). `--start N` runs seed `90 + N`; for example
`BENCH_ARGS="--rates 500 --start 19 --rounds 4 --networks moving --modes latest replay tail --tail-kbps 300"`
covers seeds 109–112. `score_replay.py --latest` needs all three modes per seed.

Two-host trials (`bench.sh`) keep every timestamp raw on its own machine and
record the clock fit in `clock`: `offset_ms` (viewer minus sender), `drift_ppm`,
`min_rtt_ms` and `error_ms` = minRTT/2 + spread/2, the bound a one-sided path
puts on every cross-machine difference. Differences below `error_ms` are "cannot
distinguish". `wire` comes from the sender's interface counters; `injected`,
`lost` and `transport` stay empty because nothing shapes the path, so
`score_replay.py` rejects these files by design. The source schedule still
applies (`--network moving` runs 20 s of motion); only its outage windows are not
emulated. See the [P1 design](../../../docs/plans/2026-12-30-p1-two-host-timeline-design.md).

`FAST_CAP=1000` (env for `bench.sh sender latest|replay`) caps the controller's
recovered (fast) rate at 1000 kbps instead of 4500 and paces at 4/3 of the cap; the
trial file gets a `-fc<kbps>` suffix and `desktop.fast_cap_kbps` records the value.

`SHAPE="delay=155,loss=1,rate=500"` (env for `bench.sh sender <mode>`) shapes the
path without netem — the fleet's Linux containers have neither `sch_netem` nor
`sch_tbf`. `delay` is milliseconds one way on both directions, `loss` percent per
datagram, `rate` a kbit/s cap with a `queue` (ms of backlog, default 230) past
which datagrams are dropped as overflow. The viewer adopts whatever shape the
sender asks for in `hello`; start it with `--shape` to serve only that one. The
control channel and the clock probes are not shaped, so `clock.error_ms` stays
that of the real path and the shaped delay shows up in the cross-machine
intervals exactly. Merged files gain a `shaper` section with both directions'
counters, and `lost` = loss + overflow + blackout. All three arms go through it:
for TailRemote the host's ICE candidate names the forwarder and the page's relay
address is learned from the page's first packet, so the host and the page only
ever see the forwarder.

Phases change the shape from a given second of the trial, separated by `+`:
`SHAPE="rate=3000+at5:rate=500+at8:rate=0"` runs wide for 5 s, narrows to 500 kbit/s,
and blacks out from 8 s (`rate=0` drops everything, counted as `blackout`); `delay`,
`loss` and `rate` may each be overridden per phase. The phase clock starts at the
`start` reply, on the forwarder's own loop clock.

Path changes (P3) need endpoints whose address changes while the processes keep
running, which the bench cannot do: it pins each side's address in `--local`. Use
the resumption CLI with `--local 0.0.0.0:<port>` (it advertises the source address
the OS picks toward the directory) inside namespaces from `p3net.sh`:

    p3net.sh up                     # nearrtc-p3a / nearrtc-p3b behind a bridge; directory at 10.77.0.254
    # The directory stays in the host namespace at its stable address; the
    # endpoints run inside the namespaces as an unprivileged user:
    resumption.py directory 10.77.0.254:45780
    sudo -u lab ip netns exec nearrtc-p3a ... resumption.py sender 10.77.0.254:45780 --local 0.0.0.0:45782 --desktop-i420 --desktop-latest
    sudo -u lab ip netns exec nearrtc-p3b ... resumption.py viewer 10.77.0.254:45780 --local 0.0.0.0:45781 |
      python3 -B frame_clock.py --out frames.txt > summary.json
    p3net.sh a-move | b-move | ab-move | a-link down && sleep 2 && p3net.sh a-link up
    p3net.sh down

`a-move` takes the sender's path 1 down and brings path 2 up (a new address, like
Wi-Fi to Ethernet); `*-link` bounces the link and keeps the address. The script
only touches `nearrtc-p3*` names, needs passwordless sudo for `ip`, refuses a
subnet the host already routes (`P3_SUBNET` overrides it) and rolls back a failed
`up`. `frame_clock.py` stamps every decoded picture with CLOCK_MONOTONIC in ms
(system-wide on Linux) and prints the gaps of 150 ms or more; line the move up
with the gap it caused by stamping the move the same way. `bench.sh sender <mode>
--seconds 60` stretches a moving trial when a link event should land inside a
bench trial. Results: [P3 结果页](../../../docs/VIDEO_P3_SWITCH_ZH.md).

On Ubuntu 24.04 containers `python3.12 -m venv` needs `python3.12-venv`, and when
rustup has no default toolchain the scripts export `RUSTUP_TOOLCHAIN=stable`, which
installs the toolchain without changing the account's default.

A macOS viewer needs `TURN_SERVER=/opt/homebrew/bin/turnserver` (brew is not on a
non-login PATH) and a `chromium` shim that names the revision Playwright installed
(`~/Library/Caches/ms-playwright/chromium-<rev>/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing`);
a `chromium-*` glob can pick a newer browser another project installed. The viewer
binds the rx worker to loopback and decodes in software (VideoToolbox hands the
page NV12, the probe wants I420); there is no `setsid`, so it exits by itself after
`--trials N`. Both halves are written under `raw/` before the `stop` reply, so a
reply lost on a slow path costs nothing:

    python3 -B multihost/merge_bench.py raw/<name>.sender.json raw/<name>.viewer.json <name>.json

Windows: CI (`rust-windows-x86_64`, `lab-python-windows`) builds the workspace and
the `neartc-video` worker and runs the bench's stdlib-only tests on
`windows-latest`. One platform fact matters for the shaper there: Windows timers
tick every 15.6 ms unless raised, so a pacer spacing below one tick (8 ms at
1 Mbit/s) can come out at a tick; the tests allow for it, and shaped Windows
runs should state it. `bench.sh` needs a POSIX shell (Git Bash) and the viewer
stops by itself after `--trials N` as on macOS.

### Reading the results

Four scripts turn a trials directory into the tables the results pages use
(run from `network-lab/video`, all stdlib except `text_ssim.py`):

    python3 -B multihost/analyze_metrics.py 'bench/trials/*.json' > metrics.jsonl   # one line per trial
    python3 -B multihost/table.py metrics-*.jsonl > table.md                          # three-arm table, mean (range) per cell
    python3 -B multihost/analyze_switch.py "$WORK_DIR" > p3.jsonl                     # path-change events vs. their presentation gap
    python3 -B multihost/text_ssim.py --source lab/focus/desk.i420 bench/trials > ssim.jsonl   # slot captures, needs av/cv2/numpy

`analyze_metrics.py` takes shell-expanded trial files (not a bare directory);
`table.py` aggregates every trial sharing a shape string and an arm, so pass
several rounds' metrics to raise `n`; trials with a fast cap (`-fc<kbps>`) or a
stretched duration (`-s<seconds>`) get their own rows. `text_ssim.py` scores
only native 1080p captures, which every arm produces through the page's
`desktopPNGs()`.
