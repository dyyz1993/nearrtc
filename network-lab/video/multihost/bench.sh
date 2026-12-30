#!/usr/bin/env bash
# Two-host per-frame timeline (docs/plans/2026-12-30-p1-two-host-timeline-design.md).
# Roles: bench_viewer.py (directory, TURN, rx worker, Chromium) runs on B;
# bench_sender.py (encode loop, tx worker or TailRemote host) runs on A, one
# trial per invocation, and merges both halves into <name>.json.
#
# Subcommands (run on the machine named in brackets):
#   viewer-start [N]   [B]  serve N trials (default: until viewer-stop)
#   viewer-stop        [B]  stop the viewer started here
#   sender <mode> [args...]  [A]  one trial; mode is latest, replay or tail
#   status             [A|B] pid liveness and the last viewer log lines
#   stop-all           [A|B] stop every role started here
#
# Pidfiles and logs live in $WORK_DIR/bench/; trials in $OUT. The pairing key
# is read from $PAIR_KEY_FILE (64 hex chars, mode 600, delivered by scp).
#
# Env (all optional). Defaults run both roles on one machine:
#   B_IP A_IP A_LOCAL CONTROL_PORT DIRECTORY_PORT
#   REPO VENV WORK_DIR PAIR_KEY_FILE SOURCE TAIL OUT
#   NETWORK RATE ROUND TAIL_KBPS IFACE FAST_CAP
#   SHAPE  path shaping for the near arms, e.g. "delay=155,loss=1,rate=500" (one-way
#          delay ms, loss %, rate cap kbps); the viewer adopts what the sender asks
#   FAST_CAP  ceiling on the recovered (fast) rate in kbps, 245..4500 (latest/replay)
set -u
: "${B_IP:=127.0.0.1}"
: "${A_IP:=127.0.0.1}"
: "${A_LOCAL:=$A_IP:45782}"
: "${CONTROL_PORT:=45790}"
: "${DIRECTORY_PORT:=45780}"
: "${REPO:=/tmp/nearrtc-video}"
: "${VENV:=$HOME/.venvs/nearrtc-video}"
: "${WORK_DIR:=/tmp/nearrtc-video-p0}"
: "${PAIR_KEY_FILE:=$HOME/.nearrtc-pair.key}"
: "${SOURCE:=/tmp/nearrtc-video-p0/lab/focus/desk.i420}"
: "${TAIL:=/tmp/nearrtc-video-p0/lab/tail}"
: "${OUT:=$WORK_DIR/bench/trials}"
: "${NETWORK:=clean}"
: "${RATE:=500}"
: "${ROUND:=1}"
R="$WORK_DIR/bench"
mkdir -p "$R" "$OUT" "$OUT/raw"
G=/usr/bin/grep
LAB="$REPO/network-lab/video/multihost"
usage() { sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'; }
case "${1:-}" in
  help|"") usage; exit 0 ;;
  viewer-start|viewer-stop|sender|status|stop-all) ;;
  *) usage >&2; exit 2 ;;
esac
[ -s "$PAIR_KEY_FILE" ] || { echo "pairing key missing: $PAIR_KEY_FILE" >&2; exit 1; }
cd "$REPO" || { echo "repo not found: $REPO" >&2; exit 1; }
. "$VENV/bin/activate" || { echo "venv not found: $VENV" >&2; exit 1; }
NEARRTC_PAIR_KEY="$(tr -d '\n' < "$PAIR_KEY_FILE")"
export NEARRTC_PAIR_KEY
export OPENBLAS_NUM_THREADS=${OPENBLAS_NUM_THREADS:-1}

alive() { [ -f "$R/$1.pid" ] && kill -0 "$(cat "$R/$1.pid")" 2>/dev/null && echo "up(pid $(cat "$R/$1.pid"))" || echo down; }

# Linux gets a session leader per role so stop can take the whole group;
# macOS has no setsid, so the viewer there exits by itself after --trials.
start() { # name, command...
  local name=$1; shift
  if command -v setsid >/dev/null; then
    nohup setsid "$@" >"$R/$name.out" 2>"$R/$name.err" </dev/null &
  else
    nohup "$@" >"$R/$name.out" 2>"$R/$name.err" </dev/null &
  fi
  echo $! >"$R/$name.pid"
  echo "$name started pid=$! at $(date -u +%FT%TZ)"
}

stop() { # name
  local name=$1 pid
  if [ -f "$R/$name.pid" ]; then
    pid=$(cat "$R/$name.pid")
    kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null
    sleep 1
    kill -KILL -- "-$pid" 2>/dev/null
    rm -f "$R/$name.pid"
    echo "$name stopped pid=$pid at $(date -u +%FT%TZ)"
  else
    echo "$name: no pidfile"
  fi
}

case "${1:-}" in
  viewer-start)
    trials=${2:-0}
    start viewer python -B "$LAB/bench_viewer.py" --bind "$B_IP" --peer "$A_IP" --source "$SOURCE" \
      --tailremote "$TAIL" --out "$OUT" --directory-port "$DIRECTORY_PORT" --control-port "$CONTROL_PORT" \
      --trials "$trials" ;;
  viewer-stop) stop viewer ;;
  sender)
    mode=${2:-}; [ -n "$mode" ] || { usage >&2; exit 2; }
    shift 2
    extra=()
    [ -n "${TAIL_KBPS:-}" ] && extra+=(--tail-kbps "$TAIL_KBPS")
    [ -n "${FAST_CAP:-}" ] && extra+=(--fast-cap "$FAST_CAP")
    [ -n "${IFACE:-}" ] && extra+=(--iface "$IFACE")
    [ -n "${SHAPE:-}" ] && extra+=(--shape "$SHAPE")
    exec python -B "$LAB/bench_sender.py" --control "$B_IP:$CONTROL_PORT" --local "$A_LOCAL" \
      --source "$SOURCE" --tailremote "$TAIL" --out "$OUT" --mode "$mode" --network "$NETWORK" \
      --rate "$RATE" --round "$ROUND" --directory-port "$DIRECTORY_PORT" ${extra[@]+"${extra[@]}"} "$@" ;;
  status)
    echo "now $(date -u +%FT%TZ)"
    printf '%-8s %s\n' viewer "$(alive viewer)"
    for n in viewer; do
      [ -f "$R/$n.err" ] || continue
      echo "-- $n.err (last 6):"
      tail -6 "$R/$n.err"
    done
    [ -f "$R/viewer.out" ] && echo "-- viewer.out: $(tail -1 "$R/viewer.out")"
    echo "-- trials: $(ls "$OUT" 2>/dev/null | $G -c -E '\.json$') json files"
    ;;
  stop-all)
    for n in viewer; do [ -f "$R/$n.pid" ] && stop "$n"; done
    echo "all-stopped at $(date -u +%FT%TZ)" ;;
  *) usage >&2; exit 2 ;;
esac
exit 0
