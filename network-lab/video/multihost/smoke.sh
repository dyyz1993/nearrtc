#!/usr/bin/env bash
# Handoff §5 (docs/VIDEO_HANDOFF_ZH.md): single-machine three-way smoke
# (latest / replay / TailRemote) with the same seed as the handoff's repeat trial.
#
# Installs what the scripts need, renders the 4K source, runs settle_bench.py,
# scores with OCR and writes an offline report. System packages (apt, sudo) and
# the Playwright Chromium are added on the machine; everything else stays under
# $WORK_DIR and $VENV. Like selfcheck.sh, every step logs and records rc/seconds.
#
#     nohup setsid bash smoke.sh > "$WORK_DIR/smoke.out" 2>&1 < /dev/null &
#
# Env (all optional): REPO VENV WORK_DIR LAB_DIR BENCH_ARGS RUSTUP_TOOLCHAIN
#   BENCH_ARGS defaults to the handoff's smoke parameters (--start 13 is seed 103).
export RUSTUP_TOOLCHAIN=${RUSTUP_TOOLCHAIN:-stable} OPENBLAS_NUM_THREADS=${OPENBLAS_NUM_THREADS:-1} OMP_THREAD_LIMIT=${OMP_THREAD_LIMIT:-1}
REPO=${REPO:-/tmp/nearrtc-video}
VENV=${VENV:-$HOME/.venvs/nearrtc-video}
export WORK_DIR=${WORK_DIR:-/tmp/nearrtc-video-p0}
out=$WORK_DIR
work=${LAB_DIR:-$WORK_DIR/lab}
BENCH_ARGS=${BENCH_ARGS:---rates 500 --start 13 --rounds 1 --networks moving --modes latest replay tail --tail-kbps 300}
mkdir -p "$out" "$WORK_DIR/bin"
export PATH="$WORK_DIR/bin:$VENV/bin:$PATH"
. "$VENV/bin/activate" || { echo "venv not found: $VENV" >&2; exit 1; }
lab="$REPO/network-lab/video"
: > "$out/summary.tsv"

step() {
  local name=$1; shift
  local start end rc
  start=$(date +%s)
  "$@" > "$out/$name.log" 2>&1
  rc=$?
  end=$(date +%s)
  printf '%s\t%s\t%ss\n' "$name" "$rc" "$((end - start))" | tee -a "$out/summary.tsv"
}

step apt bash -c 'sudo apt-get install -y -q libssl-dev libx264-dev coturn tesseract-ocr tesseract-ocr-eng fonts-noto-cjk fonts-dejavu-core'
step playwright python -m playwright install chromium
step chromium-shim bash -c '
  ch=$(ls -d "$HOME"/.cache/ms-playwright/chromium-*/chrome-linux*/chrome 2>/dev/null | head -1)
  [ -x "$ch" ] || { echo "no playwright chromium found"; exit 1; }
  printf "#!/bin/sh\nexec %s \"\$@\"\n" "$ch" > "$WORK_DIR/bin/chromium"
  chmod +x "$WORK_DIR/bin/chromium"
  echo "shim -> $ch"; chromium --version'
step clone-tail bash -c '
  mkdir -p "'"$work"'"
  [ -d "'"$work"'/tail/.git" ] || git clone -q https://github.com/lewisorton/tailremote.git "'"$work"'/tail"
  git -C "'"$work"'/tail" switch --detach aeb64bb4d9c464598ba08d858b5579ca5a609117
  git -C "'"$work"'/tail" rev-parse HEAD
  echo "linux dirty files: $(git -C "'"$work"'/tail" status --porcelain -- linux | wc -l)"'
step clone-bench bash -c '
  [ -d "'"$work"'/bench/.git" ] || git clone -q https://github.com/LewisOrton/remote-desktop-benchmark.git "'"$work"'/bench"
  git -C "'"$work"'/bench" switch --detach b6200eeb2aa10ffc5d8b37a529b6a8e7a0971fdd
  git -C "'"$work"'/bench" rev-parse HEAD'
# source.py takes ~9 min here: after frame 1023 the workload draws a WebGL
# texture and headless software rendering at 2560x1440 runs at about 1 frame/s.
step source python -B "$lab/source.py" "$work/bench" "$work/in.yuv" --width 2560 --height 1440
step focus-source bash -c '
  mkdir -p "'"$work"'/focus"
  python -B "'"$lab"'/focus_source.py" "'"$work"'/in.yuv" "'"$work"'/focus/desk.i420"
  ls -l "'"$work"'/in.yuv" "'"$work"'/focus/desk.i420"
  sha256sum "'"$work"'/focus/desk.i420"'
# shellcheck disable=SC2086  # BENCH_ARGS is a word list
step settle-bench python -B "$lab/settle_bench.py" "$work/tail" "$work/focus/desk.i420" "$work/smoke/trials" $BENCH_ARGS
step score python -B "$lab/score_replay.py" "$work/smoke/trials" --latest --ocr --csv "$work/smoke/latest-results.csv"
step report python -B "$lab/replay_report.py" "$work/smoke/trials" "$work/smoke/report.html" --latest
step wc bash -c 'wc -l "'"$work"'/smoke/latest-results.csv"; sha256sum "'"$work"'/smoke/latest-results.csv"; ls -l "'"$work"'/smoke/report.html"'
echo "ALL-DONE $(date -u +%FT%TZ)" | tee -a "$out/summary.tsv"
