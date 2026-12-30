#!/usr/bin/env bash
# Handoff §4 (docs/VIDEO_HANDOFF_ZH.md): two-machine single-path round.
# Roles: directory + viewer run on B, sender runs on A, one UDP route per endpoint.
#
# Subcommands (run on the machine named in brackets):
#   udp-echo      [B]  echo one datagram on $B_IP:45790, exit after 25 s idle
#   udp-probe     [A]  send one datagram to $B_IP:45790 and wait for the echo
#   dir-start / dir-stop        [B]  resumption.py directory on $DIR_ADDR
#   viewer-start / viewer-stop  [B]  resumption.py viewer | tslog.py | ffmpeg -f null -
#   sender-start / sender-stop  [A]  ffmpeg testsrc2 4K | resumption.py sender --desktop-i420 --desktop-latest
#   status        [A|B] pid liveness, last events, decoder frame counter, chunk count
#   stop-all      [A|B] stop every role started here
#
# Pidfiles and logs live in $WORK_DIR/round1/. The pairing key is read from
# ~/.nearrtc-pair.key (64 hex chars, mode 600, delivered by scp) and never printed.
# viewer.ts holds one line per decoded chunk: monotonic, unix, bytes.
#
# Env (all optional; defaults are the handoff's example addresses):
#   DIR_ADDR  directory, B by default       B_LOCAL  viewer bind, B
#   A_LOCAL   sender bind, A                REPO VENV WORK_DIR PAIR_KEY_FILE
set -u
: "${DIR_ADDR:=10.0.0.9:45780}"
: "${B_LOCAL:=10.0.0.9:45781}"
: "${A_LOCAL:=10.0.0.8:45782}"
: "${REPO:=/tmp/nearrtc-video}"
: "${VENV:=$HOME/.venvs/nearrtc-video}"
: "${WORK_DIR:=/tmp/nearrtc-video-p0}"
: "${PAIR_KEY_FILE:=$HOME/.nearrtc-pair.key}"
R="$WORK_DIR/round1"
mkdir -p "$R"
B_IP=${B_LOCAL%:*}
PY="python -B network-lab/video/resumption.py"
TSL="$REPO/network-lab/video/multihost/tslog.py"
G=/usr/bin/grep
usage() { sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'; }
case "${1:-}" in
  help|"") usage; exit 0 ;;
  udp-echo|udp-probe|dir-start|dir-stop|viewer-start|viewer-stop|sender-start|sender-stop|status|stop-all) ;;
  *) usage >&2; exit 2 ;;
esac
[ -s "$PAIR_KEY_FILE" ] || { echo "pairing key missing: $PAIR_KEY_FILE" >&2; exit 1; }
cd "$REPO" || { echo "repo not found: $REPO" >&2; exit 1; }
. "$VENV/bin/activate" || { echo "venv not found: $VENV" >&2; exit 1; }
NEARRTC_PAIR_KEY="$(tr -d '\n' < "$PAIR_KEY_FILE")"
export NEARRTC_PAIR_KEY
export OPENBLAS_NUM_THREADS=${OPENBLAS_NUM_THREADS:-1}

alive() { [ -f "$R/$1.pid" ] && kill -0 "$(cat "$R/$1.pid")" 2>/dev/null && echo "up(pid $(cat "$R/$1.pid"))" || echo down; }

start() { # name, command...   (setsid makes the pid a session leader; stop kills its group)
  local name=$1; shift
  nohup setsid "$@" >"$R/$name.out" 2>"$R/$name.err" </dev/null &
  echo $! >"$R/$name.pid"
  echo "$name started pid=$! at $(date -u +%FT%T.%NZ)"
}

stop() { # name
  local name=$1 pid
  if [ -f "$R/$name.pid" ]; then
    pid=$(cat "$R/$name.pid")
    kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null
    sleep 1
    kill -KILL -- "-$pid" 2>/dev/null
    rm -f "$R/$name.pid"
    echo "$name stopped pid=$pid at $(date -u +%FT%T.%NZ)"
  else
    echo "$name: no pidfile"
  fi
}

# shellcheck disable=SC2086  # $PY is "python -B <script>" and must word-split
case "${1:-}" in
  dir-start)     start dir $PY directory "$DIR_ADDR" ;;
  viewer-start)
    start viewer bash -c "$PY viewer '$DIR_ADDR' --local '$B_LOCAL' | python '$TSL' '$R/viewer.ts' | ffmpeg -hide_banner -loglevel error -stats -f h264 -i pipe:0 -f null -" ;;
  sender-start)
    start sender bash -c "ffmpeg -hide_banner -loglevel error -re -f lavfi -i testsrc2=size=1280x720:rate=30 -vf scale=3840:2160 -an -pix_fmt yuv420p -f rawvideo pipe:1 | $PY sender '$DIR_ADDR' --local '$A_LOCAL' --desktop-i420 --desktop-latest" ;;
  dir-stop)      stop dir ;;
  viewer-stop)   stop viewer ;;
  sender-stop)   stop sender ;;
  status)
    echo "now $(date -u +%FT%T.%NZ)"
    for n in dir viewer sender; do printf '%-8s %s\n' "$n" "$(alive "$n")"; done
    for n in dir viewer sender; do
      [ -f "$R/$n.err" ] || continue
      echo "-- $n.err events (last 4):"
      tr '\r' '\n' <"$R/$n.err" | $G -v -E '^frame=|^$' | tail -4
    done
    [ -f "$R/viewer.err" ] && echo "-- ffmpeg last stats: $(tr '\r' '\n' <"$R/viewer.err" | $G -E '^frame=' | tail -1)"
    [ -f "$R/viewer.ts" ] && echo "-- viewer chunks: $($G -c . "$R/viewer.ts")  last: $(tail -1 "$R/viewer.ts")"
    ;;
  stop-all)
    for n in sender viewer dir; do [ -f "$R/$n.pid" ] && stop "$n"; done
    echo "all-stopped at $(date -u +%FT%T.%NZ)" ;;
  udp-echo)
    python - "$B_IP" <<'EOF'
import socket, sys
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind((sys.argv[1], 45790)); s.settimeout(25)
try:
    d, a = s.recvfrom(2048); s.sendto(b"echo:" + d, a); print("echoed one datagram from", a, flush=True)
except socket.timeout:
    print("udp-echo: nothing arrived in 25 s", flush=True)
EOF
    ;;
  udp-probe)
    python - "$B_IP" <<'EOF'
import socket, sys, time
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.settimeout(5)
t = time.monotonic(); s.sendto(b"probe", (sys.argv[1], 45790))
try:
    d, a = s.recvfrom(2048); print("udp-probe ok rtt=%.1f ms reply=%r" % ((time.monotonic() - t) * 1000, d[:16]))
except socket.timeout:
    print("udp-probe TIMEOUT (no reply in 5 s)")
EOF
    ;;
  *) usage >&2; exit 2 ;;
esac
exit 0
