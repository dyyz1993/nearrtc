#!/usr/bin/env bash
# Latest repair A/B (docs/plans/2026-12-30-latest-repair-ab-design.md): six arms
# over the same seeds, Latest mode only, arm order rotated per seed so drift
# does not favour one arm. Each arm is one environment setting of the same build.
#
#     nohup setsid bash ab.sh > "$WORK_DIR/ab.out" 2>&1 < /dev/null &
#
# Needs selfcheck.sh's build and smoke.sh's 4K capture first. Progress and
# rc/seconds per run land in $WORK_DIR/ab.tsv; each run's log is ab-<arm>-r<num>.log.
export RUSTUP_TOOLCHAIN=${RUSTUP_TOOLCHAIN:-stable} OPENBLAS_NUM_THREADS=${OPENBLAS_NUM_THREADS:-1} OMP_THREAD_LIMIT=${OMP_THREAD_LIMIT:-1}
export WORK_DIR=${WORK_DIR:-/tmp/nearrtc-video-p0}
REPO=${REPO:-/tmp/nearrtc-video}
VENV=${VENV:-$HOME/.venvs/nearrtc-video}
export PATH="$WORK_DIR/bin:$VENV/bin:$PATH"
. "$VENV/bin/activate" || exit 1
lab="$REPO/network-lab/video"
work=${LAB_DIR:-$WORK_DIR/lab}
dest="$work/ab/trials"
mkdir -p "$dest"
: > "$WORK_DIR/ab.tsv"

arms=(base predict one_id check6 parallel combo)
log() { printf '%s\t%s\t%s\t%ss\n' "$1" "$2" "$3" "$4" | tee -a "$WORK_DIR/ab.tsv"; }
settings() {
  unset NEARRTC_LAB_PREDICT NEARRTC_LAB_ONE_ID NEARRTC_LAB_PARALLEL NEARRTC_LAB_CHECK_DELAY
  case $1 in
    predict)  export NEARRTC_LAB_PREDICT=1 ;;
    one_id)   export NEARRTC_LAB_ONE_ID=1 ;;
    check6)   export NEARRTC_LAB_CHECK_DELAY=6 ;;
    parallel) export NEARRTC_LAB_PARALLEL=1 ;;
    combo)    export NEARRTC_LAB_PREDICT=1 NEARRTC_LAB_ONE_ID=1 NEARRTC_LAB_PARALLEL=1 NEARRTC_LAB_CHECK_DELAY=6 ;;
  esac
}

n=${#arms[@]}
for num in 13 19 20 21 22; do
  for ((k = 0; k < n; k++)); do
    arm=${arms[$(( (k + num) % n ))]}
    settings "$arm"
    mkdir -p "$dest/$arm"
    start=$(date +%s)
    python -B "$lab/settle_bench.py" "$work/tail" "$work/focus/desk.i420" "$dest/$arm" \
      --rates 500 --start "$num" --rounds 1 --networks moving --modes latest \
      > "$WORK_DIR/ab-$arm-r$num.log" 2>&1
    log "$arm" "r$num" "$?" "$(( $(date +%s) - start ))"
  done
done
echo "ALL-DONE $(date -u +%FT%TZ)" | tee -a "$WORK_DIR/ab.tsv"
