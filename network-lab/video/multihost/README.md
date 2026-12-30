# Multi-host helpers

Scripts for the rounds described in [docs/VIDEO_HANDOFF_ZH.md](../../../docs/VIDEO_HANDOFF_ZH.md).
They assume the handoff setup: a clean checkout at `$REPO` (default `/tmp/nearrtc-video`),
a venv at `$VENV` (default `~/.venvs/nearrtc-video`) and scratch space under `$WORK_DIR`
(default `/tmp/nearrtc-video-p0`). Every script writes one log per step and appends
`name<TAB>rc<TAB>seconds` to `$WORK_DIR/summary.tsv`, so launch it detached and poll the
summary from the console instead of holding an SSH session open:

```bash
nohup setsid bash selfcheck.sh > "$WORK_DIR/run.out" 2>&1 < /dev/null &
```

| Script | Handoff step | Runs on | What it does |
|---|---|---|---|
| `selfcheck.sh` | §3 | each Linux machine | env dump, `cargo build --release --bin neartc-video`, `cargo test`, Python unittest, `check_desktop.py`, `check_restarts.py`, `check_failover.py` |
| `round1.sh` | §4 | A and B | `udp-probe`/`udp-echo` pre-check, then `dir-*`, `viewer-*`, `sender-*` start/stop with pidfiles, `status`, `stop-all` |
| `tslog.py` | §4 | B | pass-through between `resumption.py viewer` and ffmpeg that logs `monotonic unix bytes` per chunk to `round1/viewer.ts` |
| `smoke.sh` | §5 | one Linux machine | apt deps, Playwright Chromium + `chromium` shim, pinned upstream clones, 4K source, `settle_bench.py` smoke, OCR score, offline report |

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
the first measured run and the numbers these scripts produced.

On Ubuntu 24.04 containers `python3.12 -m venv` needs `python3.12-venv`, and when
rustup has no default toolchain the scripts export `RUSTUP_TOOLCHAIN=stable`, which
installs the toolchain without changing the account's default.
