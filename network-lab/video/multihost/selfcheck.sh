#!/usr/bin/env bash
# Handoff §3 self-check (docs/VIDEO_HANDOFF_ZH.md): environment, release build,
# Rust and Python tests, and the three loopback check scripts. Ubuntu containers
# also need `sudo apt-get install -y python3.12-venv` and, when rustup has no
# default toolchain, RUSTUP_TOOLCHAIN=stable (exported below; it never touches
# the account's rustup default).
#
# Every step writes <WORK_DIR>/<name>.log and appends name<TAB>rc<TAB>seconds to
# <WORK_DIR>/selfcheck.tsv. Launch detached and poll the summary from the console:
#     nohup setsid bash selfcheck.sh > "$WORK_DIR/run.out" 2>&1 < /dev/null &
#
# Env (all optional): REPO, VENV, WORK_DIR, RUSTUP_TOOLCHAIN.
export RUSTUP_TOOLCHAIN=${RUSTUP_TOOLCHAIN:-stable} OPENBLAS_NUM_THREADS=${OPENBLAS_NUM_THREADS:-1}
REPO=${REPO:-/tmp/nearrtc-video}
VENV=${VENV:-$HOME/.venvs/nearrtc-video}
out=${WORK_DIR:-/tmp/nearrtc-video-p0}
mkdir -p "$out"
cd "$REPO" || { echo "repo not found: $REPO" >&2; exit 1; }
. "$VENV/bin/activate" || { echo "venv not found: $VENV" >&2; exit 1; }
: > "$out/selfcheck.tsv"

step() {
  local name=$1; shift
  local start end rc
  start=$(date +%s)
  "$@" > "$out/$name.log" 2>&1
  rc=$?
  end=$(date +%s)
  printf '%s\t%s\t%ss\n' "$name" "$rc" "$((end - start))" | tee -a "$out/selfcheck.tsv"
}

step env bash -c 'git rev-parse HEAD; uname -sm; nproc; free -h | sed -n 2p; df -h "$HOME" | tail -1; rustc -V; ffmpeg -version | head -1'
step build cargo build --locked --release --manifest-path crates/Cargo.toml --bin neartc-video
step bin-test test -x crates/target/release/neartc-video
step cargo-test cargo test --locked --workspace --manifest-path crates/Cargo.toml
step py-unittest python -B -m unittest discover -s network-lab/video
step check_desktop python -B network-lab/video/check_desktop.py
step check_restarts python -B network-lab/video/check_restarts.py
step check_failover python -B network-lab/video/check_failover.py
echo "ALL-DONE $(date -u +%FT%TZ)" | tee -a "$out/selfcheck.tsv"
